//! Full-pipeline world generation parity tests comparing standalone Paper 26.3
//! `NoiseBasedChunkGenerator` (`STRUCTURE_STARTS` + `STRUCTURE_REFERENCES` + `BIOMES`
//! + `TERRAIN [NOISE + AQUIFER + SURFACE + CARVERS]` + `FEATURES [ores, rock blobs,
//! trees, vegetation, structures]`) against ZCraft's chunk generators across
//!   Overworld, The Nether, and The End. Also covers staged batches and light packets.
//!
//! Calls Paper's worldgen classes directly via `tools/PaperFullWorldgenDump.java`
//! The optional ZCRAFT_PAPER_SERVER_JAR probe additionally checks a temporary Paper server.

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
const PAPER_LIBRARIES: &str = "Paper/paper-server/.gradle/caches/paperweight/jars/minecraft";

/// The Paper reference server is a local, gitignored build artifact (not available in CI).
/// Returns `false` (and logs) when it or its resolved runtime dependencies are missing so tests skip.
fn paper_available() -> bool {
    let ok = Path::new(PAPER_JAR).exists() && Path::new(PAPER_LIBRARIES).is_dir();
    if !ok {
        assert!(
            std::env::var_os("ZCRAFT_REQUIRE_PAPER").is_none(),
            "missing Paper jar or dependencies"
        );
        eprintln!("skipping: {PAPER_JAR} or {PAPER_LIBRARIES} not found");
    }
    ok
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

fn build_paper_classpath() -> &'static str {
    static CP: OnceLock<String> = OnceLock::new();
    CP.get_or_init(|| {
        let jar = Path::new(PAPER_JAR);
        assert!(
            jar.exists(),
            "Paper/paper-server/build/tmp/macheRemapJar/unsigned-server.jar must exist"
        );
        let libraries = Path::new(PAPER_LIBRARIES);
        assert!(
            libraries.is_dir(),
            "{PAPER_LIBRARIES} must exist for Paper runtime dependencies"
        );

        let mut jars = vec![jar.to_string_lossy().into_owned()];
        collect_jars(libraries, &mut jars);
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
            .arg("tools/ChunkLightParity.java")
            .arg("tools/ChunkPacketCheck.java")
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

fn generate_paper_full_chunks_bin(
    dim: &str,
    seed: i64,
    chunks: &[ChunkPos],
    staged: bool,
) -> PathBuf {
    let out_bin = std::env::temp_dir().join(format!(
        "zcraft_paper_full_worldgen_{dim}_{seed}_{staged}_{}.bin",
        std::process::id()
    ));
    let class_dir = ensure_dumper_compiled();
    let cp = build_paper_classpath();
    let java = find_java_bin("java");

    let run_cp = format!("{}:{cp}", class_dir.display());
    let mut cmd = Command::new(&java);
    cmd.arg(format!("-Dzcraft.staged={staged}"));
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
    reference: (i64, bool),
    generate: impl Fn(ChunkPos) -> zcraft::world::Chunk,
) {
    if !paper_available() {
        return;
    }
    let (seed, staged) = reference;
    let bin_path = generate_paper_full_chunks_bin(dim, seed, chunks, staged);
    let bytes = std::fs::read(&bin_path).expect("read paper full worldgen bin");
    std::fs::remove_file(bin_path).unwrap();
    assert!(bytes.len() >= 20);

    let p_seed = i64::from_le_bytes(bytes[0..8].try_into().unwrap());
    let p_min_y = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let p_height = i32::from_le_bytes(bytes[12..16].try_into().unwrap());
    let p_chunk_count = i32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
    assert_eq!(
        (p_seed, p_min_y, p_height, p_chunk_count),
        (seed, expected_min_y, expected_height, chunks.len())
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

        let zcraft_chunk = generate(pos);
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
        "[{dim}] Full worldgen parity mismatch across {} chunks (seed={seed}, staged={staged}): \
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

    run_dimension_parity(
        "overworld",
        -64,
        384,
        12,
        &OVERWORLD_CHUNKS,
        (SEED, false),
        |pos| zcraft_gen.generate_chunk(pos),
    );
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

    run_dimension_parity(
        "the_nether",
        0,
        256,
        6,
        &NETHER_CHUNKS,
        (SEED, false),
        |pos| zcraft_gen.generate_chunk(pos),
    );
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

    run_dimension_parity("the_end", 0, 256, 2, &END_CHUNKS, (SEED, false), |pos| {
        zcraft_gen.generate_chunk(pos)
    });
}

const SEAM: [ChunkPos; 4] = [
    ChunkPos::new(-1, -1),
    ChunkPos::new(0, -1),
    ChunkPos::new(-1, 0),
    ChunkPos::ZERO,
];

#[tokio::test]
async fn nether_and_end_batches_match_negative_seed_reference() {
    if !paper_available() {
        return;
    }
    let dir = Path::new("assets/vanilla/26.3/data");
    let dims = DimensionTypeRegistry::load_from_datapack(dir);
    let seed = -42;
    let nether = NetherChunkGenerator::new(
        seed,
        &dims.nether(),
        &DimensionNoiseSettings::load_from_datapack(dir, "nether").unwrap(),
    )
    .with_vanilla_density_pipeline(dir);
    let end = EndChunkGenerator::new(
        seed,
        &dims.the_end(),
        &DimensionNoiseSettings::load_from_datapack(dir, "end").unwrap(),
    )
    .with_vanilla_density_pipeline(dir);
    for (name, generator, positions, min_states) in [
        (
            "the_nether",
            Arc::new(nether) as Arc<dyn ChunkGenerator>,
            SEAM.as_slice(),
            6,
        ),
        ("the_end", Arc::new(end), END_CHUNKS.as_slice(), 2),
    ] {
        let staged = generator.supports_staged_decoration();
        let manager = zcraft::world::ChunkManager::in_memory(generator);
        assert_eq!(
            manager.ensure_tickets_loaded(positions).await,
            positions.len()
        );
        run_dimension_parity(name, 0, 256, min_states, positions, (seed, staged), |pos| {
            manager
                .get_loaded_sync(pos)
                .unwrap()
                .read()
                .unwrap()
                .clone()
        });
    }
}

#[tokio::test]
async fn staged_overworld_matches_reference_across_negative_seam() {
    if !paper_available() {
        return;
    }
    let dir = Path::new("assets/vanilla/26.3/data");
    let positions = SEAM;
    for seed in [-42, 42] {
        let generator = NoiseChunkGenerator::new(seed).with_vanilla_density_pipeline(dir);
        let manager = zcraft::world::ChunkManager::in_memory(Arc::new(generator));
        assert_eq!(
            manager.ensure_tickets_loaded(&positions).await,
            positions.len()
        );
        run_dimension_parity("overworld", -64, 384, 12, &positions, (seed, true), |pos| {
            manager
                .get_loaded_sync(pos)
                .unwrap()
                .read()
                .unwrap()
                .clone()
        });
    }
}

#[tokio::test]
async fn chunk_packets_match_reference_light_after_boundary_edits() {
    let live_jar = std::env::var_os("ZCRAFT_PAPER_SERVER_JAR");
    let offline = paper_available();
    if !offline && live_jar.is_none() {
        return;
    }
    let manager = zcraft::world::ChunkManager::in_memory(Arc::new(zcraft::world::VoidGenerator));
    let positions = SEAM;
    manager.ensure_tickets_loaded(&positions).await;
    let mut initial = Vec::new();
    for z in -16..16 {
        for x in -16..16 {
            for y in -64..=-49 {
                initial.push((x, y, z, "stone"));
            }
        }
    }
    for z in -4..=4 {
        for x in -4..=4 {
            initial.push((x, 0, z, "stone"));
        }
    }
    initial.extend([
        (6, 15, 6, "glass"),
        (5, 16, 6, "glass"),
        (7, 16, 6, "glass"),
        (6, 16, 5, "glass"),
        (6, 16, 7, "glass"),
        (0, -2, 0, "glowstone"),
        (-5, 15, -5, "glass"),
        (6, 16, 6, "water"),
    ]);
    let frames = [
        initial,
        vec![(0, -2, 0, "air"), (0, 0, 0, "air")],
        vec![(-1, -1, -1, "glowstone"), (0, 0, 0, "stone")],
        vec![(-1, -1, -1, "air"), (6, 16, 6, "air")],
    ];
    let mut data = Vec::from((frames.len() as i32).to_be_bytes());
    for (step, edits) in frames.iter().enumerate() {
        data.extend((edits.len() as i32).to_be_bytes());
        for &(x, y, z, name) in edits {
            let id = GameRegistries::global()
                .block_state_id(&format!("minecraft:{name}"))
                .unwrap();
            for value in [x, y, z, id as i32] {
                data.extend(value.to_be_bytes());
            }
            let handle = manager
                .get_loaded_sync(ChunkPos::new(x >> 4, z >> 4))
                .unwrap();
            handle
                .write()
                .unwrap()
                .set_block((x & 15) as usize, y, (z & 15) as usize, id);
        }
        // Each edit batch changes a light source at the common corner, so
        // every chunk must receive a standalone update before any re-encode.
        let updates = if step == 0 {
            Vec::new()
        } else {
            let updates = manager.relight_around_sync(ChunkPos::ZERO);
            assert_eq!(updates.len(), positions.len());
            updates
        };
        let packets = manager.encode_chunks_batch_parallel(&positions).await;
        assert_eq!(packets.len(), positions.len());
        for (pos, body) in packets {
            assert_eq!(manager.encode_chunk_cached(pos).await.unwrap(), body);
            data.extend((body.len() as i32).to_be_bytes());
            data.extend_from_slice(&body);
            if step > 0 {
                let (_, update) = updates.iter().find(|(p, _)| *p == pos).unwrap();
                data.extend((update.len() as i32).to_be_bytes());
                data.extend_from_slice(update);
            }
        }
    }
    let path = std::env::temp_dir().join(format!("zcraft-light-{}.bin", std::process::id()));
    std::fs::write(&path, data).unwrap();
    if offline {
        let dir = ensure_dumper_compiled();
        let result = Command::new(find_java_bin("java"))
            .args([
                "-Xmx1G",
                "-cp",
                &format!("{}:{}", dir.display(), build_paper_classpath()),
                "ChunkLightParity",
            ])
            .arg(&path)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && stdout.contains("CHUNK_LIGHT_OK 4"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    if let Some(jar) = live_jar {
        let live = Command::new("python3")
            .arg("tools/paper_light_parity.py")
            .arg(jar)
            .arg(&path)
            .output()
            .unwrap();
        eprintln!("{}", String::from_utf8_lossy(&live.stdout));
        assert!(
            live.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&live.stdout),
            String::from_utf8_lossy(&live.stderr)
        );
    }
    std::fs::remove_file(path).unwrap();
}
