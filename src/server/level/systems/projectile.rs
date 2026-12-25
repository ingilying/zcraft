//! Lazy collision index for one projectile pass. Rebuild after displacement by an impact.
use crate::core::Vec3;
use crate::entity::{
    Collider, EntityId, EntityIdentity, EntityStore, LivingStats, Transform, segment_aabb_intersect,
};
use std::collections::HashMap;

#[derive(Default)]
pub(in crate::server::level) struct LivingTargets {
    buckets: HashMap<(i32, i32), Vec<(usize, hecs::Entity)>>,
}

impl LivingTargets {
    pub(in crate::server::level) fn collect(entities: &EntityStore) -> Self {
        let mut grid = Self::default();
        for (seq, (handle, tf, col)) in entities
            .query::<hecs::With<(hecs::Entity, &Transform, &Collider), &LivingStats>>()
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
        id: EntityId,
        shooter_id: Option<EntityId>,
        dim: &str,
        old_pos: Vec3,
        new_pos: Vec3,
    ) -> Option<(EntityId, f64)> {
        let mut hit_entity = None;
        let mut best_t = 2.0f64;
        let mut best_seq = usize::MAX;
        let min_x = old_pos.x.min(new_pos.x);
        let max_x = old_pos.x.max(new_pos.x);
        let min_z = old_pos.z.min(new_pos.z);
        let max_z = old_pos.z.max(new_pos.z);
        let q_min_cx = ((min_x - 0.3).floor() as i32) >> 4;
        let q_max_cx = ((max_x + 0.3).floor() as i32) >> 4;
        let q_min_cz = ((min_z - 0.3).floor() as i32) >> 4;
        let q_max_cz = ((max_z + 0.3).floor() as i32) >> 4;
        for cx in q_min_cx..=q_max_cx {
            for cz in q_min_cz..=q_max_cz {
                let Some(bucket) = self.buckets.get(&(cx, cz)) else {
                    continue;
                };
                for &(seq, handle) in bucket {
                    let mut q =
                        entities.query_handle::<(&EntityIdentity, &Transform, &Collider)>(handle);
                    let Ok((other_ident, other_tf, other_col)) = q.get() else {
                        continue;
                    };
                    let bounds = other_col.bounding_box(other_tf.position);
                    if bounds.max_x + 0.3 < min_x
                        || bounds.min_x - 0.3 > max_x
                        || bounds.max_z + 0.3 < min_z
                        || bounds.min_z - 0.3 > max_z
                        || other_ident.id == id
                        || other_ident.dimension != dim
                        || shooter_id == Some(other_ident.id)
                    {
                        continue;
                    }
                    if let Some(t) = segment_aabb_intersect(old_pos, new_pos, bounds, 0.3)
                        && (t < best_t || (t == best_t && seq < best_seq))
                    {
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
