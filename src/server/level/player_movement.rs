//! Validate client motion while leaving teleports and server-authored moves independent.
use super::{ServerLevel, world_sim::DimChunkCache};
use crate::core::Vec3;
use crate::entity::physics::{fluid_at, resolve_block_movement};
use crate::entity::{Collider, EntityId, GameMode};

pub(super) struct Contact {
    pub grounded: bool,
    pub water: bool,
    pub reset_fall: bool,
}

pub(super) fn valid_motion(from: Vec3, to: Vec3, yaw: Option<f32>, pitch: Option<f32>) -> bool {
    // Bound the block queries for a single packet. Teleports use their own path.
    from.distance_squared(to) <= 128. * 128.
        && to.x.abs() <= 30_000_000.
        && to.z.abs() <= 30_000_000.
        && to.y.abs() <= 20_000_000.
        && yaw.is_none_or(f32::is_finite)
        && pitch.is_none_or(f32::is_finite)
}

impl ServerLevel {
    pub(super) fn player_contact(
        &self,
        id: EntityId,
        from: Vec3,
        to: Vec3,
        reported_ground: bool,
    ) -> Option<Contact> {
        let player = self.entities.player(id)?;
        if player.pending_teleport_id.is_some() {
            return None;
        }
        let mut collider = self.entities.collider(id)?;
        if player.fall_flying {
            collider.height = 0.6;
        } else if player.sneaking {
            collider.height = 1.5;
        }
        let dim = self.entities.dimension(id)?;
        let mut chunks = DimChunkCache::new(&self.dimensions, &self.chunks);
        let cache = chunks.for_dim(&dim);
        let bypass = player.game_mode == GameMode::Spectator || player.riding_vehicle_id.is_some();
        if !bypass && !clear_path(cache, collider, from, to) {
            return None;
        }
        let feet = to.block_pos();
        let water = fluid_at(cache.get_block(feet), to.y, || {
            cache.get_block(feet.offset(0, 1, 0))
        })
        .water();
        let grounded = if bypass || !cache.is_loaded(feet.chunk_pos()) {
            reported_ground
        } else {
            resolve_block_movement(
                collider.bounding_box(to),
                Vec3::new(0., -1e-5, 0.),
                0.,
                false,
                |p| cache.get_block(p),
            )
            .on_ground
        };
        Some(Contact {
            grounded,
            water,
            reset_fall: bypass || player.flying || player.fall_flying || water,
        })
    }
}

pub(super) fn clear_path(
    cache: &mut super::world_sim::ChunkReadCache<'_>,
    collider: Collider,
    from: Vec3,
    to: Vec3,
) -> bool {
    let delta = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
    if delta != Vec3::ZERO {
        // Limit swept volume on long diagonals and check the entire path.
        let parts = (delta.length_squared().sqrt() / 2.).ceil().max(1.) as i32;
        let n = f64::from(parts);
        let step = Vec3::new(delta.x / n, delta.y / n, delta.z / n);
        for i in 0..parts {
            let k = f64::from(i);
            let at = Vec3::new(
                from.x + k * step.x,
                from.y + k * step.y,
                from.z + k * step.z,
            );
            let hit = resolve_block_movement(collider.bounding_box(at), step, 0., false, |p| {
                cache.get_block(p)
            });
            if hit.delta.distance_squared(step) > 1e-12 {
                return false;
            }
        }
    }
    true
}
