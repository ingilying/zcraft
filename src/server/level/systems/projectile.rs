//! Lazy collision index for one projectile pass. Rebuild after displacement by an impact.
use crate::core::{Aabb, BlockPos, Vec3};
use crate::entity::physics::first_block_hit;
use crate::entity::{
    Collider, EntityId, EntityIdentity, EntityStore, LivingStats, Transform, segment_aabb_intersect,
};
use crate::entity::{GameMode, PlayerState, ProjectileKind};
use std::collections::HashMap;

/// Entity rays stop at the first block. Parameters are relative to this clipped segment.
pub(in crate::server::level) struct Trace {
    from: Vec3,
    to: Vec3,
    margin: f64,
    arrow: bool,
}

fn clip(from: Vec3, to: Vec3, bounds: Aabb, margin: f64) -> Option<f64> {
    // AABB.clip accepts entering faces strictly inside the ray segment.
    segment_aabb_intersect(from, to, bounds, margin).filter(|&t| t > 0. && t < 1.)
}

impl Trace {
    pub fn new(from: Vec3, to: Vec3, kind: ProjectileKind, age: u32) -> Self {
        // age counts completed ticks, Paper increments tickCount before tick().
        let margin = f64::from((age.saturating_sub(1) as f32 / 20.).min(0.3));
        Self {
            from,
            to,
            margin,
            arrow: matches!(kind, ProjectileKind::Arrow | ProjectileKind::Trident),
        }
    }

    pub fn hit(&self, bounds: Aabb, mut state: impl FnMut(BlockPos) -> u32) -> Option<f64> {
        if !self.arrow {
            return clip(self.from, self.to, bounds, self.margin);
        }
        // AbstractArrow uses getManyEntityHitResult. Prefer an exact hit and
        // require an unobstructed path to the real surface for a margin hit.
        if let Some(t) = clip(self.from, self.to, bounds, 0.) {
            return Some(t);
        }
        if self.margin == 0. {
            return None;
        }
        let t = clip(self.from, self.to, bounds, self.margin)?;
        let lerp = |a: f64, b: f64| a + (b - a) * t;
        let outside = Vec3::new(
            lerp(self.from.x, self.to.x),
            lerp(self.from.y, self.to.y),
            lerp(self.from.z, self.to.z),
        );
        let center = Vec3::new(
            (bounds.min_x + bounds.max_x) * 0.5,
            (bounds.min_y + bounds.max_y) * 0.5,
            (bounds.min_z + bounds.max_z) * 0.5,
        );
        let surface = clip(outside, center, bounds, 0.)?;
        let wall = first_block_hit(outside, center, &mut state).unwrap_or(1.);
        (surface < wall).then_some(t)
    }

    pub fn priority(&self, position: Vec3, t: f64) -> f64 {
        if self.arrow {
            self.from.distance_squared(position)
        } else {
            t
        }
    }
}

#[derive(Default)]
pub(in crate::server::level) struct LivingTargets {
    buckets: HashMap<(i32, i32), Vec<(usize, hecs::Entity)>>,
}

impl LivingTargets {
    pub(in crate::server::level) fn collect(entities: &EntityStore) -> Self {
        let mut grid = Self::default();
        for (seq, (handle, tf, col)) in entities
            .query::<hecs::Without<
                hecs::With<(hecs::Entity, &Transform, &Collider), &LivingStats>,
                &crate::entity::DragonState,
            >>()
            .iter()
            .enumerate()
        {
            let bounds = col.bounding_box(tf.position);
            let min_cx = (bounds.min_x.floor() as i32) >> 4;
            let max_cx = (bounds.max_x.floor() as i32) >> 4;
            let min_cz = (bounds.min_z.floor() as i32) >> 4;
            let max_cz = (bounds.max_z.floor() as i32) >> 4;
            for cx in min_cx..=max_cx {
                for cz in min_cz..=max_cz {
                    grid.buckets
                        .entry((cx, cz))
                        .or_default()
                        .push((seq, handle));
                }
            }
        }
        grid
    }

    /// Equal intersection distances follow the original ECS query order.
    pub(in crate::server::level) fn closest_hit(
        &self,
        entities: &EntityStore,
        shooter_id: Option<EntityId>,
        pierced: &[EntityId],
        dim: &str,
        trace: &Trace,
        mut state: impl FnMut(BlockPos) -> u32,
    ) -> Option<(EntityId, f64)> {
        let mut hit_entity = None;
        let mut best_t = 2.0f64;
        let mut best_priority = f64::INFINITY;
        let (old_pos, new_pos) = (trace.from, trace.to);
        let mut best_seq = usize::MAX;
        let min_x = old_pos.x.min(new_pos.x);
        let max_x = old_pos.x.max(new_pos.x);
        let min_z = old_pos.z.min(new_pos.z);
        let max_z = old_pos.z.max(new_pos.z);
        let q_min_cx = ((min_x - trace.margin).floor() as i32) >> 4;
        let q_max_cx = ((max_x + trace.margin).floor() as i32) >> 4;
        let q_min_cz = ((min_z - trace.margin).floor() as i32) >> 4;
        let q_max_cz = ((max_z + trace.margin).floor() as i32) >> 4;
        for cx in q_min_cx..=q_max_cx {
            for cz in q_min_cz..=q_max_cz {
                let Some(bucket) = self.buckets.get(&(cx, cz)) else {
                    continue;
                };
                for &(seq, handle) in bucket {
                    let mut q = entities.query_handle::<(
                        &EntityIdentity,
                        &Transform,
                        &Collider,
                        &LivingStats,
                        Option<&PlayerState>,
                    )>(handle);
                    let Ok((other_ident, other_tf, other_col, living, player)) = q.get() else {
                        continue;
                    };
                    let bounds = other_col.bounding_box(other_tf.position);
                    if bounds.max_x + trace.margin < min_x
                        || bounds.min_x - trace.margin > max_x
                        || bounds.max_z + trace.margin < min_z
                        || bounds.min_z - trace.margin > max_z
                        || living.dead || player.is_some_and(|p|p.game_mode==GameMode::Spectator)
                        // A spanning target is indexed in multiple chunks. Visit only the
                        // first common bucket of its bounds and this query.
                        || cx != q_min_cx.max((bounds.min_x.floor() as i32)>>4)
                        || cz != q_min_cz.max((bounds.min_z.floor() as i32)>>4)
                        || other_ident.dimension != dim
                        || shooter_id == Some(other_ident.id) || pierced.contains(&other_ident.id)
                    {
                        continue;
                    }
                    if let Some(t) = trace.hit(bounds, &mut state) {
                        let priority = trace.priority(other_tf.position, t);
                        if priority > best_priority
                            || (priority == best_priority && seq >= best_seq)
                        {
                            continue;
                        }
                        best_priority = priority;
                        best_t = t;
                        best_seq = seq;
                        hit_entity = Some(other_ident.id);
                    }
                }
            }
        }
        hit_entity.map(|id| (id, best_t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn margin_grows_after_two_ticks_and_arrows_require_a_visible_surface() {
        let ray = |age, kind| {
            Trace::new(
                Vec3::new(0.5, 80.5, 0.9),
                Vec3::new(6., 80.5, 0.9),
                kind,
                age,
            )
        };
        let bounds = Aabb::new(3., 80., 1.1, 3.6, 81.8, 1.7);
        for age in 0..=1 {
            assert_eq!(ray(age, ProjectileKind::Arrow).margin, 0.);
        }
        assert_eq!(ray(2, ProjectileKind::Arrow).margin, f64::from(0.05_f32));
        assert_eq!(
            ray(7, ProjectileKind::Arrow).margin,
            ray(100, ProjectileKind::Arrow).margin
        );
        let arrow = ray(7, ProjectileKind::Arrow);
        let stone = crate::core::GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        let wall = |p: BlockPos| if p.z == 1 { stone } else { 0 };
        assert!(arrow.hit(bounds, |_| 0).is_some());
        assert!(arrow.hit(bounds, wall).is_none());
        assert!(ray(7, ProjectileKind::Snowball).hit(bounds, wall).is_some());
    }

    #[test]
    fn exact_arrow_hit_precedes_margin_and_clipped_endpoint_is_excluded() {
        let bounds = Aabb::new(3., 80., 0., 4., 81., 1.);
        let from = Vec3::new(1., 80.5, 0.5);
        let ray = |x, age| Trace::new(from, Vec3::new(x, 80.5, 0.5), ProjectileKind::Arrow, age);
        assert_eq!(ray(5., 8).hit(bounds, |_| 0), Some(0.5));
        assert_eq!(ray(3., 0).hit(bounds, |_| 0), None);
    }
}
