//! Ad-hoc diff tool: compares zcraft Overworld full chunk generation against Paper 26.3
//! (`tools/PaperFullWorldgenDump.java`) for a given seed and chunk list.
//!
//! Usage:
//!   cargo run --release --example worldgen_diff -- <seed> <cx,cz> [<cx,cz> ...]
//! Optional env:
//!   DIFF_LIMIT=<n>   max samples per block pair (default 12)
//!   DIFF_BLOCKS=a,b  only show pairs where paper or zcraft block name contains one of these

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use zcraft::core::{ChunkPos, GameRegistries};
use zcraft::world::{
    ChunkGenerator, NoiseChunkGenerator, OverworldDataPack, StructureRegistry,
};

const PAPER_JAR: &str = "Paper/paper-server/build/tmp/macheRemapJar/unsigned-server.jar";

fn java_bin(tool: &str) -> PathBuf {
    let p = PathBuf::from("/Library/Java/JavaVirtualMachines/microsoft-25.jdk/Contents/Home/bin")
        .join(tool);
    if p.exists() { p } else { PathBuf::from(tool) }
}

fn paper_classpath() -> String {
    let jar = Path::new(PAPER_JAR);
    assert!(jar.exists(), "{PAPER_JAR} missing");
    let home = std::env::var("HOME").unwrap();
    let cache = PathBuf::from(&home).join(".gradle/caches/modules-2");
    let mut jars = vec![jar.to_string_lossy().into_owned()];
    fn walk(dir: &Path, out: &mut Vec<String>) {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() { walk(&p, out); }
                else if p.extension().and_then(|s| s.to_str()) == Some("jar") {
                    out.push(p.to_string_lossy().into_owned());
                }
            }
        }
    }
    walk(&cache, &mut jars);
    jars.join(":")
}

fn ensure_dumper() -> PathBuf {
    let dir = std::env::temp_dir().join("zcraft_paper_fullworldgendump_classes");
    std::fs::create_dir_all(&dir).unwrap();
    let marker = dir.join("PaperFullWorldgenDump.class");
    let src = Path::new("tools/PaperFullWorldgenDump.java");
    let need = !marker.exists()
        || std::fs::metadata(src).and_then(|m| m.modified()).ok()
            > std::fs::metadata(&marker).and_then(|m| m.modified()).ok();
    if need {
        let out = Command::new(java_bin("javac"))
            .args(["-nowarn", "-cp", &paper_classpath(), "-d"])
            .arg(&dir)
            .arg(src)
            .output()
            .expect("javac");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    dir
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    assert!(args.len() >= 2, "usage: worldgen_diff <seed> <cx,cz> ...");
    let seed: i64 = args[0].parse().unwrap();
    let chunks: Vec<ChunkPos> = args[1..]
        .iter()
        .map(|s| {
            let (x, z) = s.split_once(',').unwrap();
            ChunkPos::new(x.parse().unwrap(), z.parse().unwrap())
        })
        .collect();
    let limit: usize = std::env::var("DIFF_LIMIT").ok().and_then(|v| v.parse().ok()).unwrap_or(12);
    let filter: Vec<String> = std::env::var("DIFF_BLOCKS")
        .ok()
        .map(|v| v.split(',').map(|s| s.to_owned()).collect())
        .unwrap_or_default();

    let class_dir = ensure_dumper();
    let cp = format!("{}:{}", class_dir.display(), paper_classpath());
    let bin = std::env::temp_dir().join(format!("zcraft_diff_{seed}.bin"));
    let mut cmd = Command::new(java_bin("java"));
    cmd.args(["-Xmx2G", "-cp", &cp, "PaperFullWorldgenDump", "overworld"])
        .arg(seed.to_string())
        .arg(&bin);
    for c in &chunks {
        cmd.arg(format!("{},{}", c.x, c.z));
    }
    let run = cmd.output().expect("java");
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    let bytes = std::fs::read(&bin).unwrap();
    let p_min_y = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let p_height = i32::from_le_bytes(bytes[12..16].try_into().unwrap());
    let p_chunk_count = i32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
    assert_eq!(p_chunk_count, chunks.len());
    let blocks_per_chunk = p_height as usize * 256;
    let rec = 8 + blocks_per_chunk * 4;

    let data_dir = Path::new("assets/vanilla/26.3/data");
    let overworld_pack = OverworldDataPack::load_from_datapack(data_dir);
    let structures = Arc::new(StructureRegistry::load_from_vanilla_datapack(data_dir));
    let generator = NoiseChunkGenerator::from_datapack(seed, overworld_pack, structures)
        .with_vanilla_density_pipeline(data_dir);
    let regs = GameRegistries::global();

    for (ci, &pos) in chunks.iter().enumerate() {
        let base = 20 + ci * rec;
        let t0 = std::time::Instant::now();
        let chunk = generator.generate_chunk(pos);
        let elapsed = t0.elapsed();
        let mut pairs: BTreeMap<(String, String), usize> = BTreeMap::new();
        let mut samples: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
        let mut total = 0usize;
        for dy in 0..p_height as usize {
            let y = p_min_y + dy as i32;
            for lz in 0..16 {
                for lx in 0..16 {
                    let idx = (dy * 16 + lz) * 16 + lx;
                    let off = base + 8 + idx * 4;
                    let ps = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
                    let zs = chunk.get_block(lx, y, lz);
                    if ps != zs {
                        total += 1;
                        let pn = regs.block_name_from_state(ps).unwrap_or_else(|| format!("#{ps}"));
                        let zn = regs.block_name_from_state(zs).unwrap_or_else(|| format!("#{zs}"));
                        let key = (pn, zn);
                        *pairs.entry(key.clone()).or_default() += 1;
                        let list = samples.entry(key).or_default();
                        if list.len() < limit {
                            list.push(format!("({},{},{})", pos.x * 16 + lx as i32, y, pos.z * 16 + lz as i32));
                        }
                    }
                }
            }
        }
        let mut sorted: Vec<_> = pairs.into_iter().collect();
        sorted.sort_by_key(|a| std::cmp::Reverse(a.1));
        println!("\n=== chunk ({},{}) total diffs: {} (gen {:?}) ===", pos.x, pos.z, total, elapsed);
        for ((p, z), count) in sorted {
            if !filter.is_empty()
                && !filter.iter().any(|f| p.contains(f.as_str()) || z.contains(f.as_str()))
            {
                continue;
            }
            let ps: Vec<&String> = samples.get(&(p.clone(), z.clone())).map(|v| v.iter().collect()).unwrap_or_default();
            println!("{count:5}x paper={p} zcraft={z}  samples: {}", ps.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" "));
        }
    }
}
