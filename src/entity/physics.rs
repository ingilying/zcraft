//! Axis-separated AABB block collision solver, gravity/drag constants, fall damage,
//! and melee knockback (`net.minecraft.world.phys.AABB` & `Entity.move`).

use crate::core::Vec3;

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

#[cfg(test)]
mod benchmark;
mod collision;
pub(crate) mod contact;
pub use contact::Stuck;
mod environment;
pub use collision::resolve_aabb_movement;
pub(crate) use collision::{
    CollisionContext, first_block_contact, first_block_face, first_block_hit,
    has_new_block_collision, offset_aabb, resolve_block_movement,
};
pub(crate) use environment::{
    Fluid, FluidCell, Liquid, body_fluid, eyes_in_water, fluid_cell, fluid_positions,
    fluid_surface, ground_friction, is_water, track_fall,
};

/// Paper 26.3 LivingEntity.calculateFallDamage with default attributes.
pub fn calculate_fall_damage(fall_distance: f64) -> f32 {
    scaled_fall_damage(fall_distance, 1.)
}

fn scaled_fall_damage(fall_distance: f64, factor: f32) -> f32 {
    ((fall_distance + 1e-6 - FALL_DAMAGE_THRESHOLD) * f64::from(factor))
        .floor()
        .max(0.0) as f32
}

/// Paper `LivingEntity.knockback` target velocity. `away` is a horizontal
/// vector pointing from the source toward the victim (normalized here).
pub fn knockback_motion(old: Vec3, on_ground: bool, away: Vec3, power: f64) -> Vec3 {
    let mut dx = away.x;
    let mut dz = away.z;
    let length_sq = dx * dx + dz * dz;
    if length_sq < 1e-5 {
        dx = 1.0;
        dz = 0.0;
    } else {
        let inv = length_sq.sqrt().recip();
        dx *= inv;
        dz *= inv;
    }
    let y = if on_ground {
        (old.y / 2.0 + power).min(0.4)
    } else {
        old.y
    };
    Vec3::new(old.x / 2.0 + dx * power, y, old.z / 2.0 + dz * power)
}

/// Computes melee knockback velocity pushing `victim` away from `attacker`.
pub fn knockback_velocity(attacker: Vec3, victim: Vec3, strength: f64) -> Vec3 {
    knockback_motion(
        Vec3::ZERO,
        true,
        Vec3::new(victim.x - attacker.x, 0., victim.z - attacker.z),
        strength,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Aabb, BlockPos};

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
    fn diagonal_corner_resolves_larger_horizontal_axis_first() {
        let body = Aabb::new(0.2, 0., 0.2, 0.8, 1., 0.8);
        for (x, z, expected_x, expected_z) in [
            (0.4, 0.8, 0.2, 0.8),
            (0.8, 0.4, 0.8, 0.2),
            (0.4, 0.4, 0.4, 0.2),
        ] {
            let hit =
                resolve_aabb_movement(body, Vec3::new(x, 0., z), |p| p == BlockPos::new(1, 0, 1));
            assert!(
                hit.delta
                    .distance_squared(Vec3::new(expected_x, 0., expected_z))
                    < 1e-16,
                "{hit:?}"
            );
        }
    }

    #[test]
    fn fall_damage_matches_vanilla_threshold() {
        assert_eq!(calculate_fall_damage(0.0), 0.0);
        assert_eq!(calculate_fall_damage(3.0), 0.0);
        assert_eq!(calculate_fall_damage(3.1), 0.0);
        assert_eq!(calculate_fall_damage(3.999), 0.0);
        assert_eq!(calculate_fall_damage(3.9999999), 1.0);
        assert_eq!(calculate_fall_damage(7.25), 4.0);
        assert_eq!(calculate_fall_damage(7.0), 4.0);
        assert_eq!(calculate_fall_damage(23.0), 20.0);
    }
}
