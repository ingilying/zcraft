//! Explosion cache regression tests and manual physics measurements.
use super::*;
use crate::core::{BlockPos, ChunkPos, Direction, GameRegistries};
use crate::entity::MobKind;
use crate::server::level::{entity_push::PushGrid, world_sim::OwnedDimChunkCache};
use crate::server::tick::TickMetrics;
use crate::world::{ChunkManager, DIM_OVERWORLD, SuperflatGenerator, chunk::PistonMove};
use std::{
    hint::black_box,
    sync::{Arc, atomic::AtomicI32},
    time::Instant,
};

async fn scene() -> ServerLevel {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    for x in -1..=0 {
        for z in -1..=0 {
            chunks.get_or_load_chunk(ChunkPos::new(x, z)).await.unwrap();
        }
    }
    ServerLevel::new(
        chunks,
        Arc::new(TickMetrics::default()),
        Arc::new(AtomicI32::new(100)),
        tokio::sync::watch::channel(false).0,
    )
    .0
}

#[tokio::test]
async fn blast_cache_matches_live_rays_and_expires_before_the_next_blast() {
    let mut level = scene().await;
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    let wall = BlockPos::new(-1, 90, 0);
    level.set_world_block(wall, stone).await;
    let center = Vec3::new(-2.5, 90.5, 0.5);
    let mut cached = BlastBlocks::new(level.chunks.clone(), center);
    // Put the entire scene outside the reference cache's central cube.
    let mut live = BlastBlocks::new(level.chunks.clone(), Vec3::ZERO);
    for x in [-14., -1., 0., 1., 12.] {
        let body = Aabb::new(x, 90., -0.5, x + 0.9, 91., 0.5);
        assert_eq!(
            exposure(&mut cached, body, center),
            exposure(&mut live, body, center)
        );
    }
    assert!(cached.reads < live.reads);
    let from = Vec3::new(1., 90.5, 0.5);
    assert!(!visible(&mut cached, from, center));
    level.set_world_block(wall, 0).await;
    let mut next = BlastBlocks::new(level.chunks.clone(), center);
    assert!(visible(&mut next, from, center));
    assert_eq!(level.chunks.loaded_chunk_count_sync(), 4);
}

#[tokio::test]
async fn crystal_range_samples_reuse_the_outer_voxels() {
    let level = scene().await;
    let center = Vec3::new(0.5, 90., 0.5);
    let body = Aabb::new(11., 90., 0.2, 11.6, 91.8, 0.8);
    let mut cache = BlastBlocks::new(level.chunks.clone(), center);
    assert_eq!(exposure(&mut cache, body, center), 1.);
    let reads = cache.reads;
    assert_eq!(exposure(&mut cache, body, center), 1.);
    assert_eq!(cache.reads, reads);
}

fn report(label: &str, mut samples: Vec<f64>) {
    samples.sort_by(f64::total_cmp);
    let p = |n: usize| samples[(samples.len() * n).div_ceil(100) - 1];
    println!(
        "P6 {label} samples={} median_us={:.3} p95_us={:.3} p99_us={:.3}",
        samples.len(),
        p(50),
        p(95),
        p(99)
    );
}

fn measure<T>(label: &str, mut f: impl FnMut() -> T) {
    for _ in 0..5 {
        black_box(f());
    }
    let mut times = Vec::new();
    for _ in 0..101 {
        let start = Instant::now();
        black_box(f());
        times.push(start.elapsed().as_secs_f64() * 1e6);
    }
    report(label, times);
}

#[tokio::test]
#[ignore = "manual release benchmark"]
async fn physics_benchmark_queries() {
    let mut level = scene().await;
    let stone = GameRegistries::global()
        .block_state_id("minecraft:stone")
        .unwrap();
    for z in -4..4 {
        for y in 90..=91 {
            level.set_world_block(BlockPos::new(0, y, z), stone).await;
        }
    }
    let mut cache = OwnedChunkReadCache::new(level.chunks.clone());
    for (label, positions) in [
        (
            "local_8192",
            [BlockPos::new(0, 90, 0), BlockPos::new(1, 90, 0)],
        ),
        (
            "seam_8192",
            [BlockPos::new(0, 90, 0), BlockPos::new(-1, 90, 0)],
        ),
    ] {
        measure(label, || {
            let mut hits = 0;
            for i in 0..8192 {
                hits += usize::from(cache.get_block(black_box(positions[i & 1])) == stone);
            }
            assert_eq!(hits, 4096);
        });
    }
    let center = Vec3::new(-2., 90.5, 0.);
    let mut bodies = Vec::new();
    for i in 0..400 {
        let pos = Vec3::new(
            (i % 20) as f64 * 0.25 - 2.375,
            90.,
            (i / 20) as f64 * 0.25 - 2.375,
        );
        let id = level.spawn_mob(MobKind::Pig, pos).unwrap();
        bodies.push(level.entities.collider(id).unwrap().bounding_box(pos));
    }
    let mut reads = 0;
    measure("exposure_400", || {
        let mut blast = BlastBlocks::new(level.chunks.clone(), center);
        let total: f64 = bodies
            .iter()
            .map(|&b| exposure(&mut blast, b, center))
            .sum();
        assert!(total > 0. && total < 400.);
        reads = blast.reads;
        black_box(total)
    });
    println!("P6 exposure_400 block_reads={reads}");
    measure("push_400", || {
        let mut grid = PushGrid::collect(
            &level.entities,
            &mut OwnedDimChunkCache::new(&level.dimensions, &level.chunks),
            &mut level.collision_counts,
        )
        .remove(DIM_OVERWORLD)
        .unwrap();
        assert_eq!(grid.len(), 400);
        for i in 0..grid.len() {
            grid.push(i, &level.entities, false);
        }
        black_box(grid);
    });
    assert_eq!(level.chunks.loaded_chunk_count_sync(), 4);
}

#[tokio::test]
#[ignore = "manual release benchmark"]
async fn physics_benchmark_pistons() {
    let mut level = scene().await;
    let state = |name| GameRegistries::global().block_state_id(name).unwrap();
    let stone = state("minecraft:stone");
    let moving = state("minecraft:moving_piston");
    let mut targets = Vec::new();
    for i in 0..64 {
        let pos = BlockPos::new((i % 8) * 4 - 16, 90, (i / 8) * 4 - 16);
        let start = Vec3::new(f64::from(pos.x) + 0.5, 90., f64::from(pos.z) + 0.5);
        let id = level.spawn_mob(MobKind::Pig, start).unwrap();
        let handle = level.chunks.get_loaded_sync(pos.chunk_pos()).unwrap();
        let (x, _, z) = pos.section_local();
        handle
            .write()
            .unwrap()
            .set_block(x.into(), pos.y, z.into(), moving);
        targets.push((pos, start, id, handle));
    }
    for i in 0..448 {
        level
            .spawn_mob(
                MobKind::Pig,
                Vec3::new(f64::from(i % 28) - 14., 100., f64::from(i / 28) - 8.),
            )
            .unwrap();
    }
    let mut times = Vec::new();
    for n in 0..106 {
        for (pos, start, id, handle) in &targets {
            level.set_entity_position(*id, *start);
            handle
                .write()
                .unwrap()
                .piston_destinations
                .insert(*pos, PistonMove::new(stone, Direction::East, true));
            level.chunks.queue_piston(*pos);
        }
        let start = Instant::now();
        level.tick_piston_moves().await;
        let elapsed = start.elapsed().as_secs_f64() * 1e6;
        if n >= 5 {
            times.push(elapsed);
        }
        assert_eq!(level.chunks.take_pistons().len(), 64);
        for (_, p, id, _) in &targets {
            assert!((level.entity_position(*id).unwrap().x - p.x - 0.46).abs() < 1e-6);
        }
    }
    assert_eq!(level.chunks.loaded_chunk_count_sync(), 4);
    report("sweep_64x512", times);
}
