//! Block collision queries shared by server-driven entities.
use super::CollisionResult;
use crate::core::{Aabb, BlockPos, Vec3};
use crate::world::BlockCollisionTable;
use smallvec::SmallVec;

const EPS: f64 = 1e-7;
const FULL_BLOCK: [[f64; 6]; 1] = [[0., 0., 0., 1., 1., 1.]];

impl CollisionResult {
    /// Stop only the blocked horizontal components. Vertical restitution is entity-specific.
    pub(crate) fn stop_blocked_axes(&self, velocity: &mut Vec3) {
        if (self.delta.x - velocity.x).abs() > 1e-9 {
            velocity.x = 0.;
        }
        if (self.delta.z - velocity.z).abs() > 1e-9 {
            velocity.z = 0.;
        }
    }
}

/// Compatibility entry point for worlds containing only full cubes.
pub fn resolve_aabb_movement(
    body: Aabb,
    delta: Vec3,
    mut is_solid: impl FnMut(BlockPos) -> bool,
) -> CollisionResult {
    resolve(body, delta, 0., false, |pos| {
        if is_solid(pos) { &FULL_BLOCK } else { &[] }
    })
}

pub(crate) fn resolve_block_movement(
    body: Aabb,
    delta: Vec3,
    step: f64,
    grounded: bool,
    mut state: impl FnMut(BlockPos) -> u32,
) -> CollisionResult {
    let table = BlockCollisionTable::global();
    resolve(body, delta, step, grounded, |pos| table.boxes(state(pos)))
}

fn resolve(
    body: Aabb,
    delta: Vec3,
    step: f64,
    grounded: bool,
    mut shapes: impl FnMut(BlockPos) -> &'static [[f64; 6]],
) -> CollisionResult {
    let can_step = step > 0. && (grounded || delta.y < 0.) && (delta.x != 0. || delta.z != 0.);
    let swept = Aabb::new(
        body.min_x + delta.x.min(0.),
        body.min_y + delta.y.min(0.),
        body.min_z + delta.z.min(0.),
        body.max_x + delta.x.max(0.),
        body.max_y + delta.y.max(if can_step { step } else { 0. }),
        body.max_z + delta.z.max(0.),
    );
    // Include shapes projecting out of their block (e.g. fences and moving pistons).
    let mut boxes = SmallVec::<[Aabb; 8]>::new();
    for y in (swept.min_y - 0.5).floor() as i32..=(swept.max_y + 0.25).floor() as i32 {
        for z in (swept.min_z - 0.25).floor() as i32..=(swept.max_z + 0.25).floor() as i32 {
            for x in (swept.min_x - 0.25).floor() as i32..=(swept.max_x + 0.25).floor() as i32 {
                let pos = BlockPos::new(x, y, z);
                for &shape in shapes(pos) {
                    let bb = BlockCollisionTable::world_box(shape, pos);
                    if swept.intersects(&bb) {
                        boxes.push(bb);
                    }
                }
            }
        }
    }
    let mut moved = sweep(body, delta, &boxes);
    let landed = delta.y < 0. && moved.y > delta.y;
    if can_step && (grounded || landed) && (moved.x != delta.x || moved.z != delta.z) {
        // Paper Entity.collide tries the lowest height that improves horizontal progress.
        let base_y = if landed { moved.y } else { 0. };
        let base = offset_aabb(body, 0., base_y, 0.);
        let mut heights: SmallVec<[f64; 8]> = boxes
            .iter()
            .map(|b| b.max_y - base.min_y)
            .filter(|&h| h > EPS && h <= step + EPS)
            .collect();
        heights.sort_unstable_by(f64::total_cmp);
        heights.dedup();
        for height in heights {
            let candidate = sweep(base, Vec3::new(delta.x, height, delta.z), &boxes);
            if candidate.x * candidate.x + candidate.z * candidate.z
                > moved.x * moved.x + moved.z * moved.z
            {
                moved = Vec3::new(candidate.x, base_y + candidate.y, candidate.z);
                break;
            }
        }
    }
    let vertical_collision = (moved.y - delta.y).abs() > 1e-9;
    CollisionResult {
        delta: moved,
        on_ground: vertical_collision && (delta.y < 0. || moved.y > delta.y),
        horizontal_collision: (moved.x - delta.x).abs() > 1e-9 || (moved.z - delta.z).abs() > 1e-9,
        vertical_collision,
    }
}

// Each axis sees the box translated by all preceding axes.
fn sweep(body: Aabb, delta: Vec3, boxes: &[Aabb]) -> Vec3 {
    let mut min = [body.min_x, body.min_y, body.min_z];
    let mut max = [body.max_x, body.max_y, body.max_z];
    let mut d = [delta.x, delta.y, delta.z];
    let order = if delta.x.abs() < delta.z.abs() {
        [1, 2, 0]
    } else {
        [1, 0, 2]
    };
    for axis in order {
        if d[axis] == 0. {
            continue;
        }
        let u = (axis + 1) % 3;
        let v = (axis + 2) % 3;
        for b in boxes {
            let lo = [b.min_x, b.min_y, b.min_z];
            let hi = [b.max_x, b.max_y, b.max_z];
            if max[u] <= lo[u] + EPS
                || min[u] >= hi[u] - EPS
                || max[v] <= lo[v] + EPS
                || min[v] >= hi[v] - EPS
            {
                continue;
            }
            if d[axis] > 0. && max[axis] <= lo[axis] + EPS {
                d[axis] = d[axis].min((lo[axis] - max[axis]).max(0.));
            } else if d[axis] < 0. && min[axis] >= hi[axis] - EPS {
                d[axis] = d[axis].max((hi[axis] - min[axis]).min(0.));
            }
            if d[axis] == 0. {
                break;
            }
        }
        min[axis] += d[axis];
        max[axis] += d[axis];
    }
    Vec3::new(d[0], d[1], d[2])
}

pub(crate) fn offset_aabb(a: Aabb, dx: f64, dy: f64, dz: f64) -> Aabb {
    Aabb::new(
        a.min_x + dx,
        a.min_y + dy,
        a.min_z + dz,
        a.max_x + dx,
        a.max_y + dy,
        a.max_z + dz,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLAB: [[f64; 6]; 1] = [[0., 0., 0., 1., 0.5, 1.]];

    #[test]
    fn landing_can_step_under_low_ceiling_and_stop_at_next_wall() {
        // Only 0.55 blocks of clearance. A fixed 0.6-block lift would fail.
        let body = Aabb::new(0.2, 0., 0.2, 0.8, 1.45, 0.8);
        for (start_y, grounded) in [(0., true), (0.1, false)] {
            let mut velocity = Vec3::new(1.6, -0.2, 0.1);
            let result = resolve(
                offset_aabb(body, 0., start_y, 0.),
                velocity,
                0.6,
                grounded,
                |p| match (p.x, p.y, p.z) {
                    (_, -1 | 2, 0) | (2, 0, 0) => &FULL_BLOCK,
                    (1, 0, 0) => &SLAB,
                    _ => &[],
                },
            );
            assert!(result.on_ground && result.horizontal_collision);
            assert!((result.delta.y + start_y - 0.5).abs() < EPS);
            assert!((result.delta.x - 1.2).abs() < EPS);
            result.stop_blocked_axes(&mut velocity);
            assert_eq!(velocity, Vec3::new(0., -0.2, 0.1));
        }
    }

    #[test]
    fn airborne_motion_does_not_step_without_landing() {
        let body = Aabb::new(0.2, 0.1, 0.2, 0.8, 1.9, 0.8);
        let hit = resolve(body, Vec3::new(1., -0.05, 0.), 0.6, false, |p| {
            if p == BlockPos::new(1, 0, 0) {
                &SLAB
            } else {
                &[]
            }
        });
        assert!(!hit.on_ground);
        assert!((hit.delta.x - 0.2).abs() < EPS);
        assert_eq!(hit.delta.y, -0.05);
    }

    #[test]
    fn negative_sweep_stops_at_nearest_block_across_chunk_boundary() {
        let body = Aabb::new(-14.8, 0., 0.2, -14.2, 1., 0.8);
        let hit = resolve_aabb_movement(body, Vec3::new(-5., 0., 0.), |p| matches!(p.x, -19 | -17));
        assert!((hit.delta.x + 1.2).abs() < EPS);
    }
}
