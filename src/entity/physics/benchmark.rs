//! Run with cargo test --release --lib physics_benchmark -- --ignored --nocapture
use super::collision::{first_block_hit, resolve_block_movement};
use crate::core::{Aabb, BlockPos, GameRegistries, Vec3};
use std::{hint::black_box, time::Instant};

fn measure<T>(name: &str, mut query: impl FnMut() -> T) {
    const RUNS: u32 = 50_000;
    for _ in 0..1000 {
        black_box(query());
    }
    let mut samples = [0.; 9];
    for sample in &mut samples {
        let start = Instant::now();
        for _ in 0..RUNS {
            black_box(query());
        }
        *sample = start.elapsed().as_secs_f64() * 1e9 / f64::from(RUNS);
    }
    samples.sort_by(f64::total_cmp);
    println!("{name}: {:.1} ns/query (median of 9 x {RUNS})", samples[4]);
}

#[test]
#[ignore = "manual release benchmark"]
fn physics_benchmark() {
    let reg = GameRegistries::global();
    let stone = reg.block_state_id("minecraft:stone").unwrap();
    let slab = reg.block_state_id("minecraft:stone_slab").unwrap();
    let body = Aabb::new(0.2, 1., 0.2, 0.8, 2.8, 0.8);
    let terrain = |p: BlockPos| match (p.x, p.y, p.z) {
        (_, 0, _) | (6, 1, _) => stone,
        (1, 1, 0) => slab,
        _ => 0,
    };
    // Measure narrow-phase and candidate enumeration with synthetic, in-memory block reads.
    let query =
        |motion| resolve_block_movement(black_box(body), black_box(motion), 0.6, true, terrain);
    assert!(query(Vec3::new(0., -0.08, 0.)).on_ground);
    assert_eq!(query(Vec3::new(0.5, -0.08, 0.)).delta.y, 0.5);
    measure("ground contact", || query(Vec3::new(0., -0.08, 0.)));
    measure("diagonal slab step", || query(Vec3::new(0.5, -0.08, 0.1)));
    let ray = || {
        first_block_hit(
            black_box(Vec3::new(0., 1.75, 0.5)),
            black_box(Vec3::new(9., 1.75, 0.5)),
            terrain,
        )
    };
    assert!((ray().unwrap() - 2. / 3.).abs() < 1e-7);
    measure("9-block projectile", ray);
}
