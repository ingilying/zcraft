//! Arrow / thrown projectile simulation helpers (Phase 5 Step 10).

use crate::core::{Aabb, Vec3};

/// Supported projectile kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectileKind {
    Arrow,
    LlamaSpit,
    Snowball,
    Egg,
    EnderPearl,
    WindCharge,
    EnderEye,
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
            Self::LlamaSpit => "minecraft:llama_spit",
            Self::Snowball => "minecraft:snowball",
            Self::Egg => "minecraft:egg",
            Self::EnderPearl => "minecraft:ender_pearl",
            Self::WindCharge => "minecraft:wind_charge",
            Self::EnderEye => "minecraft:eye_of_ender",
            Self::SplashPotion => "minecraft:splash_potion",
            Self::SmallFireball => "minecraft:small_fireball",
            Self::LargeFireball => "minecraft:fireball",
            Self::FishingBobber => "minecraft:fishing_bobber",
            Self::Trident => "minecraft:trident",
        }
    }

    pub(crate) fn collider(self) -> super::Collider {
        let size = match self {
            Self::Arrow | Self::Trident => 0.5,
            Self::SmallFireball | Self::WindCharge => 0.3125,
            Self::LargeFireball => 1.,
            _ => 0.25,
        };
        super::Collider::new(size * 0.5, size)
    }

    /// Return this tick's displacement and next tick's velocity. Arrows
    /// apply air drag and gravity after flight, thrown items before flight.
    pub(crate) fn flight(self, velocity: Vec3, water: bool) -> (Vec3, Vec3) {
        let scale = |k: f64| Vec3::new(velocity.x * k, velocity.y * k, velocity.z * k);
        match self {
            Self::Arrow | Self::Trident | Self::LlamaSpit => {
                let drag = if water && self == Self::Arrow {
                    0.6
                } else {
                    0.99
                };
                let mut next = scale(f64::from(drag as f32));
                next.y -= self.gravity();
                // AbstractArrow captures movement before water/air inertia and gravity.
                (velocity, next)
            }
            Self::LargeFireball | Self::SmallFireball => {
                let speed = velocity.length_squared().sqrt();
                let acceleration = if speed > 0. { 0.1 / speed } else { 0. };
                let next = scale((1. + acceleration) * if water { 0.8 } else { 0.95 });
                (next, next)
            }
            Self::EnderEye | Self::WindCharge => (velocity, velocity),
            _ => {
                let drag = f64::from(if water { 0.8_f32 } else { 0.99_f32 });
                let mut next = scale(drag);
                next.y = (velocity.y - self.gravity()) * drag;
                (next, next)
            }
        }
    }

    /// Paper `EntityType` eye height for this projectile type.
    pub fn eye_height(self) -> f64 {
        match self {
            Self::Arrow | Self::Trident => 0.13,
            Self::SmallFireball => 0.265625,
            Self::WindCharge => 0.,
            Self::LargeFireball => 0.85,
            _ => 0.2125,
        }
    }

    pub fn gravity(self) -> f64 {
        match self {
            Self::LlamaSpit => 0.06,
            Self::Arrow | Self::Trident => 0.05,
            Self::Snowball | Self::Egg | Self::EnderPearl | Self::FishingBobber => 0.03,
            Self::SplashPotion => 0.05,
            Self::SmallFireball | Self::LargeFireball | Self::EnderEye | Self::WindCharge => 0.0,
        }
    }
}

/// Values are snapshotted when the weapon fires, before the shooter can swap items.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ArrowEffects {
    pub critical: bool,
    pub burning: bool,
    pub punch: u8,
    pub piercing: u8,
    pub pierced: Vec<i32>,
    /// Optional tipped-arrow / mob-variant status effect `(effect_name, duration_ticks, amplifier)`.
    pub effect: Option<(&'static str, i32, i32)>,
}
impl ArrowEffects {
    pub fn from_weapon(stack: &super::ItemStack, critical: bool) -> Self {
        let level = |name| super::mining::enchantment_level(stack, name).unwrap_or(0);
        Self {
            critical,
            burning: level("minecraft:flame") > 0,
            punch: level("minecraft:punch"),
            piercing: level("minecraft:piercing"),
            pierced: Vec::new(),
            effect: None,
        }
    }

    pub fn damage(&self, base: f32, speed: f64) -> f32 {
        use rand::Rng;
        let damage = (f64::from(speed as f32) * f64::from(base)).ceil() as i32;
        if self.critical {
            damage.saturating_add(rand::thread_rng().gen_range(0..damage / 2 + 2)) as f32
        } else {
            damage as f32
        }
    }
}

/// Runtime data attached to projectile entities.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectileData {
    pub arrow: ArrowEffects,
    pub kind: ProjectileKind,
    pub shooter_id: Option<i32>,
    pub left_owner: bool,
    /// Arrows store base damage per unit of impact speed.
    pub damage: f32,
    pub age: u32,
    pub potion_name: Option<String>,
    pub ender_eye: Option<EnderEyeFlight>,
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

/// Flight target and deterministic expiry outcome for a thrown eye.
#[derive(Debug, Clone, PartialEq)]
pub struct EnderEyeFlight {
    pub target: Vec3,
    pub survives: bool,
    pub item: super::ItemStack,
}

impl EnderEyeFlight {
    pub fn new(origin: Vec3, target: Vec3, roll: u32, item: super::ItemStack) -> Self {
        let dx = target.x - origin.x;
        let dz = target.z - origin.z;
        let horizontal = dx.hypot(dz);
        let target = if horizontal > 12.0 {
            Vec3::new(
                origin.x + 12.0 * dx / horizontal,
                origin.y + 8.0,
                origin.z + 12.0 * dz / horizontal,
            )
        } else {
            target
        };
        Self {
            target,
            survives: roll != 0,
            item,
        }
    }

    pub fn next_velocity(&self, position: Vec3, velocity: Vec3) -> Vec3 {
        let dx = self.target.x - position.x;
        let dz = self.target.z - position.z;
        let horizontal = dx.hypot(dz);
        let speed = velocity.x.hypot(velocity.z);
        let mut next_speed = speed + (horizontal - speed) * 0.0025;
        let mut vy = velocity.y;
        if horizontal < 1.0 {
            next_speed *= 0.8;
            vy *= 0.8;
        }
        let wanted_y = if position.y - velocity.y < self.target.y {
            1.0
        } else {
            -1.0
        };
        let scale = if horizontal == 0.0 {
            0.0
        } else {
            next_speed / horizontal
        };
        Vec3::new(dx * scale, vy + (wanted_y - vy) * 0.015, dz * scale)
    }
}
