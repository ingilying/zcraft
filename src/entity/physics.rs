//! Axis-separated AABB block collision solver, gravity/drag constants, fall damage,
//! and melee knockback (`net.minecraft.world.phys.AABB` & `Entity.move`).

use crate::core::{Aabb, BlockPos, Vec3};

/// Living entity downward acceleration per tick (`blocks / tick^2`).
pub const LIVING_GRAVITY: f64 = 0.08;

/// Dropped item downward acceleration per tick (`blocks / tick^2`).
pub const ITEM_GRAVITY: f64 = 0.04;

/// Vertical air drag factor per tick.
pub const VERTICAL_DRAG: f64 = 0.98;

/// Horizontal air/ground drag factor per tick.
pub const HORIZONTAL_DRAG: f64 = 0.91;

/// Minimum fall distance (in blocks) before fall damage begins (vanilla = 3.0).
pub const FALL_DAMAGE_THRESHOLD: f64 = 3.0;

/// Result of resolving an entity's movement against solid world blocks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CollisionResult {
    pub delta: Vec3,
    pub on_ground: bool,
    pub horizontal_collision: bool,
    pub vertical_collision: bool,
}

/// Resolves `delta` movement for `aabb` against full-cube solid blocks using vanilla's
/// axis-separated sweep order (`Y`, then `X`, then `Z`).
pub fn resolve_aabb_movement<F>(aabb: Aabb, delta: Vec3, mut is_solid: F) -> CollisionResult
where
    F: FnMut(BlockPos) -> bool,
{
    let mut cur = aabb;
    let mut dy = delta.y;
    let mut dx = delta.x;
    let mut dz = delta.z;

    // 1. Resolve Y axis
    if dy != 0.0 {
        let swept = expand_aabb(cur, 0.0, dy, 0.0);
        for pos in overlapping_blocks(swept) {
            if !is_solid(pos) {
                continue;
            }
            let block = block_aabb(pos);
            if overlaps_xz(cur, block) {
                if dy > 0.0 && cur.max_y <= block.min_y + 1e-7 {
                    dy = dy.min(block.min_y - cur.max_y);
                } else if dy < 0.0 && cur.min_y >= block.max_y - 1e-7 {
                    dy = dy.max(block.max_y - cur.min_y);
                }
            }
        }
        cur = offset_aabb(cur, 0.0, dy, 0.0);
    }

    // 2. Resolve X axis
    if dx != 0.0 {
        let swept = expand_aabb(cur, dx, 0.0, 0.0);
        for pos in overlapping_blocks(swept) {
            if !is_solid(pos) {
                continue;
            }
            let block = block_aabb(pos);
            if overlaps_yz(cur, block) {
                if dx > 0.0 && cur.max_x <= block.min_x + 1e-7 {
                    dx = dx.min(block.min_x - cur.max_x);
                } else if dx < 0.0 && cur.min_x >= block.max_x - 1e-7 {
                    dx = dx.max(block.max_x - cur.min_x);
                }
            }
        }
        cur = offset_aabb(cur, dx, 0.0, 0.0);
    }

    // 3. Resolve Z axis
    if dz != 0.0 {
        let swept = expand_aabb(cur, 0.0, 0.0, dz);
        for pos in overlapping_blocks(swept) {
            if !is_solid(pos) {
                continue;
            }
            let block = block_aabb(pos);
            if overlaps_xy(cur, block) {
                if dz > 0.0 && cur.max_z <= block.min_z + 1e-7 {
                    dz = dz.min(block.min_z - cur.max_z);
                } else if dz < 0.0 && cur.min_z >= block.max_z - 1e-7 {
                    dz = dz.max(block.max_z - cur.min_z);
                }
            }
        }
    }

    let vertical_collision = (dy - delta.y).abs() > 1e-9;
    let horizontal_collision = (dx - delta.x).abs() > 1e-9 || (dz - delta.z).abs() > 1e-9;
    let on_ground = vertical_collision && delta.y < 0.0;

    CollisionResult {
        delta: Vec3::new(dx, dy, dz),
        on_ground,
        horizontal_collision,
        vertical_collision,
    }
}

/// Computes vanilla fall damage (`ceil(fall_distance - 3.0)` clamped to `>= 0.0`).
pub fn calculate_fall_damage(fall_distance: f64) -> f32 {
    if fall_distance <= FALL_DAMAGE_THRESHOLD {
        0.0
    } else {
        (fall_distance - FALL_DAMAGE_THRESHOLD).ceil() as f32
    }
}

/// Computes melee knockback velocity pushing `victim` away from `attacker`.
pub fn knockback_velocity(attacker: Vec3, victim: Vec3, strength: f64) -> Vec3 {
    let mut dx = victim.x - attacker.x;
    let mut dz = victim.z - attacker.z;
    let dist_sq = dx * dx + dz * dz;
    if dist_sq < 1e-6 {
        dx = 1.0;
        dz = 0.0;
    } else {
        let inv = dist_sq.sqrt().recip();
        dx *= inv;
        dz *= inv;
    }
    Vec3::new(dx * strength, 0.4, dz * strength)
}

fn block_aabb(pos: BlockPos) -> Aabb {
    Aabb::new(
        f64::from(pos.x),
        f64::from(pos.y),
        f64::from(pos.z),
        f64::from(pos.x + 1),
        f64::from(pos.y + 1),
        f64::from(pos.z + 1),
    )
}

fn expand_aabb(a: Aabb, dx: f64, dy: f64, dz: f64) -> Aabb {
    Aabb {
        min_x: if dx < 0.0 { a.min_x + dx } else { a.min_x },
        min_y: if dy < 0.0 { a.min_y + dy } else { a.min_y },
        min_z: if dz < 0.0 { a.min_z + dz } else { a.min_z },
        max_x: if dx > 0.0 { a.max_x + dx } else { a.max_x },
        max_y: if dy > 0.0 { a.max_y + dy } else { a.max_y },
        max_z: if dz > 0.0 { a.max_z + dz } else { a.max_z },
    }
}

fn offset_aabb(a: Aabb, dx: f64, dy: f64, dz: f64) -> Aabb {
    Aabb {
        min_x: a.min_x + dx,
        min_y: a.min_y + dy,
        min_z: a.min_z + dz,
        max_x: a.max_x + dx,
        max_y: a.max_y + dy,
        max_z: a.max_z + dz,
    }
}

fn overlapping_blocks(a: Aabb) -> impl Iterator<Item = BlockPos> {
    let min_x = (a.min_x - 1e-7).floor() as i32;
    let max_x = (a.max_x + 1e-7).floor() as i32;
    let min_y = (a.min_y - 1e-7).floor() as i32;
    let max_y = (a.max_y + 1e-7).floor() as i32;
    let min_z = (a.min_z - 1e-7).floor() as i32;
    let max_z = (a.max_z + 1e-7).floor() as i32;

    (min_y..=max_y).flat_map(move |y| {
        (min_z..=max_z).flat_map(move |z| (min_x..=max_x).map(move |x| BlockPos::new(x, y, z)))
    })
}

fn overlaps_xz(a: Aabb, b: Aabb) -> bool {
    a.max_x > b.min_x + 1e-7
        && a.min_x < b.max_x - 1e-7
        && a.max_z > b.min_z + 1e-7
        && a.min_z < b.max_z - 1e-7
}

fn overlaps_yz(a: Aabb, b: Aabb) -> bool {
    a.max_y > b.min_y + 1e-7
        && a.min_y < b.max_y - 1e-7
        && a.max_z > b.min_z + 1e-7
        && a.min_z < b.max_z - 1e-7
}

fn overlaps_xy(a: Aabb, b: Aabb) -> bool {
    a.max_x > b.min_x + 1e-7
        && a.min_x < b.max_x - 1e-7
        && a.max_y > b.min_y + 1e-7
        && a.min_y < b.max_y - 1e-7
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aabb_stops_flush_on_floor_and_wall() {
        // Player standing at (0.5, 1.5, 0.5) falling -2.0 onto a solid floor at y=0 (top=1.0)
        // and moving +1.0 toward a wall at x=2 (min_x=2.0)
        let player = Aabb::new(0.2, 1.5, 0.2, 0.8, 3.3, 0.8);
        let res = resolve_aabb_movement(player, Vec3::new(2.0, -2.0, 0.0), |pos| {
            pos.y == 0 || (pos.x == 2 && pos.y >= 1)
        });

        assert!(res.on_ground);
        assert!(res.vertical_collision);
        assert!(res.horizontal_collision);
        assert!((res.delta.y - (-0.5)).abs() < 1e-9);
        assert!((res.delta.x - 1.2).abs() < 1e-9);
    }

    #[test]
    fn fall_damage_matches_vanilla_threshold() {
        assert_eq!(calculate_fall_damage(0.0), 0.0);
        assert_eq!(calculate_fall_damage(3.0), 0.0);
        assert_eq!(calculate_fall_damage(3.1), 1.0);
        assert_eq!(calculate_fall_damage(7.0), 4.0);
        assert_eq!(calculate_fall_damage(23.0), 20.0);
    }
}
