//! Arrow / thrown projectile simulation helpers (Phase 5 Step 10).

use crate::core::{Aabb, Vec3};

/// Supported projectile kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectileKind {
    Arrow,
    Snowball,
    Egg,
    EnderPearl,
    SplashPotion,
    SmallFireball,
    LargeFireball,
    FishingBobber,
    Trident,
}

impl ProjectileKind {
    pub fn entity_type_name(self) -> &'static str {
        match self {
            Self::Arrow => "minecraft:arrow",
            Self::Snowball => "minecraft:snowball",
            Self::Egg => "minecraft:egg",
            Self::EnderPearl => "minecraft:ender_pearl",
            Self::SplashPotion => "minecraft:splash_potion",
            Self::SmallFireball => "minecraft:small_fireball",
            Self::LargeFireball => "minecraft:fireball",
            Self::FishingBobber => "minecraft:fishing_bobber",
            Self::Trident => "minecraft:trident",
        }
    }

    pub fn gravity(self) -> f64 {
        match self {
            Self::Arrow | Self::Trident => 0.05,
            Self::Snowball | Self::Egg | Self::EnderPearl | Self::FishingBobber => 0.03,
            Self::SplashPotion => 0.05,
            Self::SmallFireball | Self::LargeFireball => 0.0,
        }
    }
}

/// Runtime data attached to projectile entities.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectileData {
    pub kind: ProjectileKind,
    pub shooter_id: Option<i32>,
    pub damage: f32,
    pub age: u32,
    pub potion_name: Option<String>,
}

/// Computes the launch velocity from MC yaw/pitch and charge fraction `0.0..=1.0`.
pub fn launch_velocity(yaw: f32, pitch: f32, speed: f64) -> Vec3 {
    let yaw = f64::from(yaw).to_radians();
    let pitch = f64::from(pitch).to_radians();
    let x = -yaw.sin() * pitch.cos();
    let y = -pitch.sin();
    let z = yaw.cos() * pitch.cos();
    Vec3::new(x * speed, y * speed, z * speed)
}

/// Slab ray/segment vs expanded AABB intersection; returns hit `t` in `0.0..=1.0`.
pub fn segment_aabb_intersect(start: Vec3, end: Vec3, aabb: Aabb, expand: f64) -> Option<f64> {
    let min = [
        aabb.min_x - expand,
        aabb.min_y - expand,
        aabb.min_z - expand,
    ];
    let max = [
        aabb.max_x + expand,
        aabb.max_y + expand,
        aabb.max_z + expand,
    ];
    let s = [start.x, start.y, start.z];
    let e = [end.x, end.y, end.z];
    let mut t_min = 0.0f64;
    let mut t_max = 1.0f64;
    for axis in 0..3 {
        let dir = e[axis] - s[axis];
        if dir.abs() < 1e-9 {
            if s[axis] < min[axis] || s[axis] > max[axis] {
                return None;
            }
        } else {
            let inv = 1.0 / dir;
            let mut t1 = (min[axis] - s[axis]) * inv;
            let mut t2 = (max[axis] - s[axis]) * inv;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            t_min = t_min.max(t1);
            t_max = t_max.min(t2);
            if t_min > t_max {
                return None;
            }
        }
    }
    Some(t_min)
}
