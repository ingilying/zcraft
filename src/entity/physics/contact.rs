//! Paper Entity.move restitution, followed by stepOn and entityInside effects.
use super::{CollisionResult, ITEM_GRAVITY, LIVING_GRAVITY};
use crate::core::{BlockPos, GameRegistries, Vec3};
use crate::entity::Collider;
use smallvec::SmallVec;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Stuck {
    #[default]
    Free,
    Web,
    Snow,
}

impl Stuck {
    /// Entity.move consumes the previous contact once, clearing momentum but
    /// still sweeping the scaled displacement.
    pub(crate) fn take_motion(&mut self, velocity: &mut Vec3) -> Vec3 {
        let (xz, y) = match std::mem::take(self) {
            Self::Free => return *velocity,
            Self::Web => (0.25, f64::from(0.05_f32)),
            Self::Snow => (f64::from(0.9_f32), 1.5),
        };
        let delta = Vec3::new(velocity.x * xz, velocity.y * y, velocity.z * xz);
        *velocity = Vec3::ZERO;
        delta
    }
}

pub(crate) fn name(state: u32) -> &'static str {
    GameRegistries::global()
        .block_name_static_from_state(state)
        .unwrap_or("")
}

pub(crate) fn climbable(state: u32) -> bool {
    state != 0
        && crate::core::TagRegistry::global().has_block_tag("minecraft:climbable", name(state))
}

pub(crate) fn surface(
    at: Vec3,
    grounded: bool,
    mut read: impl FnMut(BlockPos) -> u32,
) -> &'static str {
    if !grounded {
        return "";
    }
    name(read(Vec3::new(at.x, at.y - 1e-6, at.z).block_pos()))
}

pub(crate) fn restitution(hit: CollisionResult, velocity: &mut Vec3, surface: &str, living: bool) {
    hit.stop_blocked_axes(velocity);
    if hit.vertical_collision {
        let gravity = if living { LIVING_GRAVITY } else { ITEM_GRAVITY };
        velocity.y = if hit.on_ground && surface == "minecraft:slime_block" && -velocity.y > gravity
        {
            let fraction = hit.delta.y / velocity.y;
            let drag = 1. + fraction * (f64::from(0.98_f32) - 1.);
            let bounce = if living { 1. } else { f64::from(0.8_f32) };
            (fraction * gravity - velocity.y) * drag * bounce
        } else {
            0.
        };
    }
    if surface == "minecraft:honey_block" {
        scale_horizontal(velocity, f64::from(0.4_f32));
    }
}

fn scale_horizontal(v: &mut Vec3, scale: f64) {
    v.x *= scale;
    v.z *= scale;
}

pub(crate) fn step_on(surface: &str, v: &mut Vec3) {
    if surface == "minecraft:slime_block" && v.y.abs() < 0.1 {
        scale_horizontal(v, 0.4 + v.y.abs() * 0.2);
    }
}

#[derive(Default)]
pub(crate) struct Contacts {
    pub stuck: Stuck,
    pub sliding: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Body {
    Item,
    Living,
    Spider,
}

pub(crate) struct Sweep {
    pub from: Vec3,
    pub to: Vec3,
    pub requested: Vec3,
    pub collider: Collider,
    pub grounded: bool,
    pub body: Body,
}

impl Sweep {
    pub fn inside(&self, v: &mut Vec3, mut read: impl FnMut(BlockPos) -> u32) -> Contacts {
        let mut contacts = Contacts::default();
        let mut visited = SmallVec::<[BlockPos; 4]>::new();
        let mut previous = None;
        let mut visit = |at, direction: Vec3| {
            let b = self.collider.bounding_box(at);
            let min = [b.min_x, b.min_y, b.min_z].map(|n| (n + 1e-5).floor() as i32);
            let max = [b.max_x, b.max_y, b.max_z].map(|n| (n - 1e-5).floor() as i32);
            if previous.replace((min, max)) == Some((min, max)) {
                return;
            }
            // BlockPos.betweenCornersInDirection starts at the trailing corner.
            let axes = if direction == Vec3::ZERO {
                [0, 1, 2]
            } else if direction.z.abs() > direction.x.abs() {
                [1, 2, 0]
            } else {
                [1, 0, 2]
            };
            let dir = [direction.x, direction.y, direction.z];
            let count = (0..3).map(|i| max[i] - min[i] + 1).product::<i32>();
            for mut index in 0..count {
                let mut xyz = min;
                for i in axes {
                    let size = max[i] - min[i] + 1;
                    let offset = index % size;
                    index /= size;
                    xyz[i] = if dir[i] < 0. {
                        max[i] - offset
                    } else {
                        min[i] + offset
                    };
                }
                let [x, y, z] = xyz;
                let pos = BlockPos::new(x, y, z);
                let state = read(pos);
                if state == 0 || visited.contains(&pos) {
                    continue;
                }
                match name(state) {
                    "minecraft:cobweb" if self.body != Body::Spider => contacts.stuck = Stuck::Web,
                    "minecraft:powder_snow"
                        if self.body == Body::Item
                            || name(read(self.to.block_pos())) == "minecraft:powder_snow" =>
                    {
                        contacts.stuck = Stuck::Snow
                    }
                    "minecraft:honey_block"
                        if !self.grounded && self.to.y <= y as f64 + 0.9375 - 1e-7 =>
                    {
                        let old_y = v.y / f64::from(0.98_f32) + 0.08;
                        let distance = (self.to.x - x as f64 - 0.5)
                            .abs()
                            .max((self.to.z - z as f64 - 0.5).abs());
                        if old_y < -0.08 && distance + 1e-7 > 0.4375 + self.collider.half_width {
                            if old_y < -0.13 {
                                scale_horizontal(v, -0.05 / old_y);
                            }
                            v.y = -0.13 * f64::from(0.98_f32);
                            contacts.sliding = true;
                        }
                    }
                    _ => continue,
                }
                visited.push(pos);
            }
        };
        let mut at = self.from;
        let dx = self.to.x - at.x;
        let dz = self.to.z - at.z;
        let mut axes = [(0., self.to.y - at.y, 0.), (dx, 0., 0.), (0., 0., dz)];
        if self.requested.z.abs() > self.requested.x.abs() {
            axes.swap(1, 2);
        }
        // Keep the traversal bounded even for large impulses. Always inspect the destination.
        let mut budget = 16;
        for (x, y, z) in axes {
            let length = x.abs() + y.abs() + z.abs();
            if length == 0. {
                continue;
            }
            let dir = Vec3::new(x, y, z);
            visit(at, dir);
            let steps = length.ceil() as usize;
            for i in 1..=steps.min(budget) {
                let t = i as f64 / steps as f64;
                visit(Vec3::new(at.x + x * t, at.y + y * t, at.z + z * t), dir);
                budget -= 1;
            }
            at = Vec3::new(at.x + x, at.y + y, at.z + z);
        }
        if budget == 0 || self.from == self.to {
            visit(self.to, Vec3::ZERO);
        }
        contacts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossing_in_reverse_keeps_only_the_last_multiplier() {
        let web = GameRegistries::global()
            .block_state_id("minecraft:cobweb")
            .unwrap();
        let snow = GameRegistries::global()
            .block_state_id("minecraft:powder_snow")
            .unwrap();
        let mut v = Vec3::new(-3., 0., 0.);
        let mut hit = Sweep {
            from: Vec3::new(4.5, 0.5, 0.5),
            to: Vec3::new(1.5, 0.5, 0.5),
            requested: v,
            collider: Collider::new(0.125, 0.25),
            body: Body::Item,
            grounded: false,
        }
        .inside(&mut v, |p| match p.x {
            3 => snow,
            2 => web,
            _ => 0,
        });
        assert_eq!(hit.stuck, Stuck::Web);
        assert_eq!(hit.stuck.take_motion(&mut v).x, -0.75);
        assert_eq!(v, Vec3::ZERO);
        assert_eq!(hit.stuck, Stuck::Free);
    }

    #[test]
    fn living_snow_requires_feet_inside_and_spiders_ignore_webs() {
        let state = |name| GameRegistries::global().block_state_id(name).unwrap();
        let web = state("minecraft:cobweb");
        let snow = state("minecraft:powder_snow");
        let at = Vec3::new(0.5, 0., 0.5);
        let check = |body, feet, head| {
            let mut velocity = Vec3::ZERO;
            Sweep {
                from: at,
                to: at,
                requested: velocity,
                collider: Collider::new(0.25, 1.8),
                body,
                grounded: false,
            }
            .inside(&mut velocity, |p| if p.y == 0 { feet } else { head })
            .stuck
        };
        assert_eq!(check(Body::Living, 0, snow), Stuck::Free);
        assert_eq!(check(Body::Living, snow, web), Stuck::Web);
        assert_eq!(check(Body::Spider, snow, web), Stuck::Snow);
        assert_eq!(check(Body::Spider, web, 0), Stuck::Free);
    }

    #[test]
    fn gravity_alone_does_not_restart_slime_bounces() {
        let mut v = Vec3::new(1., -ITEM_GRAVITY, 0.);
        restitution(
            CollisionResult {
                delta: Vec3::new(1., 0., 0.),
                on_ground: true,
                vertical_collision: true,
                horizontal_collision: false,
            },
            &mut v,
            "minecraft:slime_block",
            false,
        );
        step_on("minecraft:slime_block", &mut v);
        assert_eq!(v, Vec3::new(0.4, 0., 0.));
    }
}
