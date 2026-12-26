//! Reproducible release-mode benchmark for Overworld, Nether, and The End chunk generation.
//!
//! Run with:
//! `cargo run --release --locked --example worldgen_bench`

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use zcraft::core::ChunkPos;
use zcraft::world::{
    Chunk, ChunkGenerator, ChunkManager, DimensionNoiseSettings, DimensionTypeRegistry,
    EndChunkGenerator, NetherChunkGenerator, NoiseChunkGenerator, OverworldDataPack,
    StructureRegistry,
};

const DEFAULT_SEED: i64 = 42;

fn fnv1a_update(mut h: u64, v: u64) -> u64 {
    h ^= v;
    h.wrapping_mul(0x1000_0000_01B3)
}

fn hash_chunk_blocks(chunk: &Chunk, min_y: i32, height: i32) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    h = fnv1a_update(h, chunk.pos().x as i64 as u64);
    h = fnv1a_update(h, chunk.pos().z as i64 as u64);
    for dy in 0..height {
        let y = min_y + dy;
        for lz in 0..16usize {
            for lx in 0..16usize {
                h = fnv1a_update(h, u64::from(chunk.get_block(lx, y, lz)));
            }
        }
    }
    h
}

fn summarize_ms(samples: &[Duration]) -> (f64, f64, f64) {
    let mut ms: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    ms.sort_unstable_by(f64::total_cmp);
    let mean = ms.iter().sum::<f64>() / ms.len().max(1) as f64;
    let p95_idx = ((ms.len() * 95).div_ceil(100)).saturating_sub(1);
    let p95 = ms.get(p95_idx).copied().unwrap_or(0.0);
    let max = ms.last().copied().unwrap_or(0.0);
    (mean, p95, max)
}

#[tokio::main]
async fn main() {
    let seed: i64 = std::env::var("ZCRAFT_WORLDGEN_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_SEED);
    let dir = Path::new("assets/vanilla/26.3/data");
    assert!(
        dir.is_dir(),
        "expected vanilla 26.3 datapack at {}",
        dir.display()
    );

    println!("=== ZCraft Worldgen Benchmark (release, seed={seed}) ===");

    // 1. Overworld pipeline init, spawn search, stronghold ring search
    let t_init = Instant::now();
    let overworld_pack = OverworldDataPack::load_from_datapack(dir);
    let structures = Arc::new(StructureRegistry::load_from_vanilla_datapack(dir));
    let overworld = NoiseChunkGenerator::from_datapack(seed, overworld_pack, structures)
        .with_vanilla_density_pipeline(dir);
    let ow_init_ms = t_init.elapsed().as_secs_f64() * 1000.0;
    println!("overworld.init_ms={ow_init_ms:.2}");

    let t_spawn = Instant::now();
    let origin = overworld.spawn_origin_chunk();
    let ow_spawn_ms = t_spawn.elapsed().as_secs_f64() * 1000.0;
    println!(
        "overworld.spawn_origin_ms={ow_spawn_ms:.2} origin=({},{})",
        origin.x, origin.z
    );

    let t_sh = Instant::now();
    let strongholds = overworld.stronghold_positions();
    let ow_sh_ms = t_sh.elapsed().as_secs_f64() * 1000.0;
    let mut sh_hash: u64 = 0xCBF2_9CE4_8422_2325;
    for pos in strongholds {
        sh_hash = fnv1a_update(sh_hash, pos.x as i64 as u64);
        sh_hash = fnv1a_update(sh_hash, pos.z as i64 as u64);
    }
    println!(
        "overworld.stronghold_first_ms={ow_sh_ms:.2} count={} hash={sh_hash:016x}",
        strongholds.len()
    );

    // 2. Overworld serial terrain (7x7 = 49 chunks; covers 3x3 decor with 5x5 terrain radius)
    let mut terrain_map: HashMap<ChunkPos, Arc<Chunk>> = HashMap::with_capacity(49);
    let mut terrain_samples = Vec::with_capacity(49);
    for dz in -3..=3 {
        for dx in -3..=3 {
            let pos = ChunkPos::new(origin.x + dx, origin.z + dz);
            let t0 = Instant::now();
            let chunk = overworld.generate_terrain(pos);
            terrain_samples.push(t0.elapsed());
            terrain_map.insert(pos, Arc::new(chunk));
        }
    }
    let (t_mean, t_p95, t_max) = summarize_ms(&terrain_samples);
    println!(
        "overworld.terrain_serial n={} mean={t_mean:.2} p95={t_p95:.2} max={t_max:.2} ms",
        terrain_samples.len()
    );

    // 3. Overworld warm serial decoration (3x3 = 9 chunks, strongholds & terrain already warm)
    let mut decor_samples = Vec::with_capacity(9);
    let mut decor_hash: u64 = 0xCBF2_9CE4_8422_2325;
    for dz in -1..=1 {
        for dx in -1..=1 {
            let pos = ChunkPos::new(origin.x + dx, origin.z + dz);
            let t0 = Instant::now();
            let chunk =
                overworld.generate_chunk_with_terrain(pos, &|p| Arc::clone(&terrain_map[&p]));
            decor_samples.push(t0.elapsed());
            decor_hash = fnv1a_update(decor_hash, hash_chunk_blocks(&chunk, -64, 384));
        }
    }
    let (d_mean, d_p95, d_max) = summarize_ms(&decor_samples);
    println!(
        "overworld.decor_warm_serial n={} mean={d_mean:.2} p95={d_p95:.2} max={d_max:.2} ms hash={decor_hash:016x}",
        decor_samples.len()
    );

    // 4. Overworld parallel ChunkManager 15x15 (225 chunks = view_distance 6 + 1 lighting border)
    let ow_mgr = Arc::new(ChunkManager::in_memory(Arc::new(overworld)));
    let mut ring7 = Vec::with_capacity(225);
    for dz in -7..=7 {
        for dx in -7..=7 {
            ring7.push(ChunkPos::new(origin.x + dx, origin.z + dz));
        }
    }
    let t_par = Instant::now();
    let loaded = ow_mgr.ensure_tickets_loaded(&ring7).await;
    let par_ms = t_par.elapsed().as_secs_f64() * 1000.0;
    let mut par_hash: u64 = 0xCBF2_9CE4_8422_2325;
    for &pos in &ring7 {
        let handle = ow_mgr.get_loaded_sync(pos).expect("loaded chunk");
        let guard = handle.read().expect("chunk lock");
        par_hash = fnv1a_update(par_hash, hash_chunk_blocks(&guard, -64, 384));
    }
    println!(
        "overworld.parallel_15x15 chunks={loaded} wall_ms={par_ms:.2} ms_per_chunk={:.2} hash={par_hash:016x}",
        par_ms / loaded.max(1) as f64
    );

    // 5. Overworld parallel light + encode for inner 13x13 (169 chunks)
    let mut ring6 = Vec::with_capacity(169);
    for dz in -6..=6 {
        for dx in -6..=6 {
            ring6.push(ChunkPos::new(origin.x + dx, origin.z + dz));
        }
    }
    let t_enc = Instant::now();
    let encoded = ow_mgr.encode_chunks_batch_parallel(&ring6).await;
    let enc_ms = t_enc.elapsed().as_secs_f64() * 1000.0;
    let enc_bytes: usize = encoded.iter().map(|(_, b)| b.len()).sum();
    // Audit both channels outside the timed region in deterministic request order.
    assert_eq!(encoded.len(), ring6.len());
    let mut light_hash = 0xCBF2_9CE4_8422_2325;
    for (pos, _) in &encoded {
        let handle = ow_mgr.get_loaded_sync(*pos).expect("lit chunk");
        let chunk = handle.read().expect("chunk lock");
        for layer in chunk
            .block_light()
            .unwrap()
            .iter()
            .chain(chunk.sky_light().unwrap())
        {
            for &byte in layer.as_bytes() {
                light_hash = fnv1a_update(light_hash, u64::from(byte));
            }
        }
    }
    println!(
        "overworld.light_encode_13x13 chunks={} wall_ms={enc_ms:.2} ms_per_chunk={:.2} bytes={enc_bytes} light_hash={light_hash:016x}",
        encoded.len(),
        enc_ms / encoded.len().max(1) as f64
    );

    // 6. Overworld incremental 15 edge chunks (player moves 1 chunk forward)
    let mut edge = Vec::with_capacity(15);
    for dz in -7..=7 {
        edge.push(ChunkPos::new(origin.x + 8, origin.z + dz));
    }
    let t_inc = Instant::now();
    let inc_loaded = ow_mgr.ensure_tickets_loaded(&edge).await;
    let inc_ms = t_inc.elapsed().as_secs_f64() * 1000.0;
    let mut inc_hash: u64 = 0xCBF2_9CE4_8422_2325;
    for &pos in &edge {
        let handle = ow_mgr.get_loaded_sync(pos).expect("edge chunk");
        let guard = handle.read().expect("chunk lock");
        inc_hash = fnv1a_update(inc_hash, hash_chunk_blocks(&guard, -64, 384));
    }
    println!(
        "overworld.incremental_15 chunks={inc_loaded} wall_ms={inc_ms:.2} ms_per_chunk={:.2} hash={inc_hash:016x}",
        inc_ms / inc_loaded.max(1) as f64
    );

    // 7. Nether baseline (11x11 = 121 chunks)
    let dim_types = DimensionTypeRegistry::load_from_datapack(dir);
    let t_ni = Instant::now();
    let nether_settings = DimensionNoiseSettings::load_from_datapack(dir, "nether")
        .unwrap_or_else(DimensionNoiseSettings::nether_default);
    let nether = NetherChunkGenerator::new(seed, &dim_types.nether(), &nether_settings)
        .with_vanilla_density_pipeline(dir);
    let ni_ms = t_ni.elapsed().as_secs_f64() * 1000.0;
    let nether_mgr = Arc::new(ChunkManager::in_memory(Arc::new(nether)));
    let mut ring5 = Vec::with_capacity(121);
    for dz in -5..=5 {
        for dx in -5..=5 {
            ring5.push(ChunkPos::new(dx, dz));
        }
    }
    let t_np = Instant::now();
    let n_loaded = nether_mgr.ensure_tickets_loaded(&ring5).await;
    let np_ms = t_np.elapsed().as_secs_f64() * 1000.0;
    let mut n_hash: u64 = 0xCBF2_9CE4_8422_2325;
    for &pos in &ring5 {
        let handle = nether_mgr.get_loaded_sync(pos).expect("nether chunk");
        let guard = handle.read().expect("chunk lock");
        n_hash = fnv1a_update(n_hash, hash_chunk_blocks(&guard, 0, 128));
    }
    println!(
        "nether.init_ms={ni_ms:.2} parallel_11x11 chunks={n_loaded} wall_ms={np_ms:.2} ms_per_chunk={:.2} hash={n_hash:016x}",
        np_ms / n_loaded.max(1) as f64
    );

    // 8. End baseline (11x11 = 121 chunks)
    let t_ei = Instant::now();
    let end_settings = DimensionNoiseSettings::load_from_datapack(dir, "end")
        .unwrap_or_else(DimensionNoiseSettings::end_default);
    let end = EndChunkGenerator::new(seed, &dim_types.the_end(), &end_settings)
        .with_vanilla_density_pipeline(dir);
    let ei_ms = t_ei.elapsed().as_secs_f64() * 1000.0;
    let end_mgr = Arc::new(ChunkManager::in_memory(Arc::new(end)));
    let t_ep = Instant::now();
    let e_loaded = end_mgr.ensure_tickets_loaded(&ring5).await;
    let ep_ms = t_ep.elapsed().as_secs_f64() * 1000.0;
    let mut e_hash: u64 = 0xCBF2_9CE4_8422_2325;
    for &pos in &ring5 {
        let handle = end_mgr.get_loaded_sync(pos).expect("end chunk");
        let guard = handle.read().expect("chunk lock");
        e_hash = fnv1a_update(e_hash, hash_chunk_blocks(&guard, 0, 128));
    }
    println!(
        "end.init_ms={ei_ms:.2} parallel_11x11 chunks={e_loaded} wall_ms={ep_ms:.2} ms_per_chunk={:.2} hash={e_hash:016x}",
        ep_ms / e_loaded.max(1) as f64
    );
}
