use super::super::world_sim::{DimChunkCache, fluid_level_of};
use crate::core::{Direction, GameRegistries};
use crate::entity::{
    ActivationState, EntityIdentity, EntityKind, EntityStore, Transform, Velocity,
};

/// Applies gentle flowing-water push velocity to dropped items and mobs immersed in water.
pub(in crate::server::level) fn push_by_water(
    entities: &mut EntityStore,
    mut chunk_cache: DimChunkCache<'_>,
) -> usize {
    static WATER_RANGE: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    let water_range = *WATER_RANGE.get_or_init(|| {
        GameRegistries::global()
            .block_state_range("minecraft:water")
            .map(|(start, count, _)| (start, start + count))
    });
    let is_water = |state: u32| -> bool {
        water_range.is_some_and(|(start, end)| state >= start && state < end)
    };

    let mut count = 0usize;

    for (ident, tf, vel, act) in entities.query_mut::<(
        &EntityIdentity,
        &mut Transform,
        &mut Velocity,
        &ActivationState,
    )>() {
        if !act.active || !matches!(ident.kind, EntityKind::Item | EntityKind::Mob) {
            continue;
        }
        count += 1;

        let dim = &ident.dimension;
        let bp = tf.position.block_pos();
        let cache = chunk_cache.for_dim(dim);
        let st = cache.get_block(bp);
        if !is_water(st) {
            continue;
        }
        let cur_lvl = fluid_level_of(st);
        let cur_eff = if cur_lvl >= 8 { 0 } else { cur_lvl };
        let mut push_x = 0.0f64;
        let mut push_z = 0.0f64;
        for (dir, dx, dz) in [
            (Direction::North, 0.0, -1.0),
            (Direction::South, 0.0, 1.0),
            (Direction::West, -1.0, 0.0),
            (Direction::East, 1.0, 0.0),
        ] {
            let ns = cache.get_block(bp.relative(dir));
            if is_water(ns) {
                let nl = fluid_level_of(ns);
                let ne = if nl >= 8 { 0 } else { nl };
                if ne > cur_eff {
                    push_x += dx;
                    push_z += dz;
                }
            }
        }
        if push_x != 0.0 || push_z != 0.0 {
            let len = (push_x * push_x + push_z * push_z).sqrt();
            vel.0.x += (push_x / len) * 0.014;
            vel.0.z += (push_z / len) * 0.014;
            tf.position.x += (push_x / len) * 0.05;
            tf.position.z += (push_z / len) * 0.05;
            tf.dirty = true;
        }
    }
    count
}
