//! Living-entity part of ServerExplosion. Evaluate rays against the intact terrain.
use super::{ServerLevel, world_sim::OwnedChunkReadCache};
use crate::api::DamageKind;
use crate::core::{Aabb, BlockPos, Vec3};
use crate::entity::{
    Collider, EntityId, EntityIdentity, EntityKind, GameMode, LivingStats, MobCore, PlayerState,
    ProjectileData, Transform, VehicleData, Velocity,
};
use crate::world::BlockCollisionTable;
use std::collections::HashMap;

#[cfg(test)]
mod benchmark;

// All exposure samples in one blast see intact terrain. Keep only the central
// 32³ cells (a crystal reaches 12 blocks plus the target's hitbox).
// Allocate horizontal slices on demand. Never reuse across blasts.
struct BlastBlocks {
    origin: BlockPos,
    states: [Vec<u32>; 32],
    chunks: OwnedChunkReadCache,
    #[cfg(test)]
    reads: usize,
}

impl BlastBlocks {
    fn new(chunks: std::sync::Arc<crate::world::ChunkManager>, center: Vec3) -> Self {
        Self {
            origin: center.block_pos(),
            states: Default::default(),
            chunks: OwnedChunkReadCache::new(chunks),
            #[cfg(test)]
            reads: 0,
        }
    }

    fn get_block(&mut self, pos: BlockPos) -> u32 {
        let offset = |v: i32, origin| v.wrapping_sub(origin).wrapping_add(16) as u32;
        let x = offset(pos.x, self.origin.x);
        let y = offset(pos.y, self.origin.y);
        let z = offset(pos.z, self.origin.z);
        if (x | y | z) >= 32 {
            return self.read(pos);
        }
        let y = y as usize;
        if self.states[y].is_empty() {
            self.states[y].resize(1024, u32::MAX);
        }
        let index = (x | (z << 5)) as usize;
        if self.states[y][index] == u32::MAX {
            self.states[y][index] = self.read(pos);
        }
        self.states[y][index]
    }

    fn read(&mut self, pos: BlockPos) -> u32 {
        #[cfg(test)]
        {
            self.reads += 1;
        }
        self.chunks.get_block(pos)
    }
}

fn visible(cache: &mut BlastBlocks, from: Vec3, to: Vec3) -> bool {
    let shapes = BlockCollisionTable::global();
    // Walk voxel boundaries in increasing segment parameter, including the
    // origin and destination voxels. Test the actual collider in each voxel.
    let mut block = from.block_pos();
    let end = to.block_pos();
    let axis = |start: f64, finish: f64| {
        let d = finish - start;
        if d == 0. {
            return (0, f64::INFINITY, f64::INFINITY);
        }
        let step = if d > 0. { 1 } else { -1 };
        let edge = start.floor() + if step > 0 { 1. } else { 0. };
        (step, (edge - start) / d, 1. / d.abs())
    };
    let (sx, mut x, dx) = axis(from.x, to.x);
    let (sy, mut y, dy) = axis(from.y, to.y);
    let (sz, mut z, dz) = axis(from.z, to.z);
    loop {
        let state = cache.get_block(block);
        if state != 0 && shapes.ray_intersects(state, block, from, to) {
            return false;
        }
        if block == end {
            return true;
        }
        if block.x == end.x {
            x = f64::INFINITY;
        }
        if block.y == end.y {
            y = f64::INFINITY;
        }
        if block.z == end.z {
            z = f64::INFINITY;
        }
        if x < y && x < z {
            block.x += sx;
            x += dx;
        } else if y < z {
            block.y += sy;
            y += dy;
        } else {
            block.z += sz;
            z += dz;
        }
    }
}

fn exposure(cache: &mut BlastBlocks, bb: Aabb, center: Vec3) -> f64 {
    let step = |len: f64| 1. / (len * 2. + 1.);
    let offset = |s: f64| (1. - (1. / s).floor() * s) / 2.;
    let (w, h) = (bb.max_x - bb.min_x, bb.max_y - bb.min_y);
    let (xs, ys, zs) = (step(w), step(h), step(bb.max_z - bb.min_z));
    // Most pillar-top blasts have open sky between the crystal and player.
    // If every voxel in the sample envelope is air, all rays are clear.
    let bounds = |a: f64, b: f64, c: f64| a.min(c).floor() as i32..=b.max(c).floor() as i32;
    let xr = bounds(bb.min_x, bb.max_x + offset(xs), center.x);
    let yr = bounds(bb.min_y, bb.max_y, center.y);
    let zr = bounds(bb.min_z, bb.max_z + offset(zs), center.z);
    if xr
        .size_hint()
        .0
        .saturating_mul(yr.size_hint().0)
        .saturating_mul(zr.size_hint().0)
        <= 128
        && yr.clone().all(|y| {
            zr.clone().all(|z| {
                xr.clone()
                    .all(|x| cache.get_block(BlockPos::new(x, y, z)) == 0)
            })
        })
    {
        return 1.;
    }
    let mut hits = 0;
    let mut count = 0;
    let mut x = 0.;
    while x <= 1. {
        let mut y = 0.;
        while y <= 1. {
            let mut z = 0.;
            while z <= 1. {
                let from = Vec3::new(
                    bb.min_x + x * w + offset(xs),
                    bb.min_y + y * h,
                    bb.min_z + z * (bb.max_z - bb.min_z) + offset(zs),
                );
                hits += i32::from(visible(cache, from, center));
                count += 1;
                z += zs;
            }
            y += ys;
        }
        x += xs;
    }
    f64::from(hits as f32 / count as f32)
}

impl ServerLevel {
    pub(super) fn blast_living(
        &mut self,
        dim: &str,
        owner: Option<EntityId>,
        center: Vec3,
        radius: f32,
    ) -> HashMap<EntityId, Vec3> {
        self.blast_impulses(dim, owner, center, radius, false)
    }

    pub(super) async fn wind_burst(&mut self, dim: &str, center: Vec3) {
        let radius = 1.2_f32;
        let impulses = self.blast_impulses(dim, None, center, radius, true);
        self.trigger_wind_blocks(dim, center, radius).await;
        let particle = crate::core::GameplayTables::global()
            .particle_type_id("minecraft:gust_emitter_small")
            .unwrap_or_default() as i32;
        for (id, tf, _) in self
            .entities
            .query::<(&EntityIdentity, &Transform, &PlayerState)>()
            .iter()
        {
            if id.dimension != dim || tf.position.distance_squared(center) >= 4096. {
                continue;
            }
            let packet = crate::protocol::packets::encode_explode(
                center,
                radius,
                0,
                impulses.get(&id.id).copied(),
                particle,
                "minecraft:entity.wind_charge.wind_burst",
                true,
            );
            self.net.send_to(
                id.id,
                super::OutboundPacket::new(crate::protocol::packets::ids::PLAY_CB_EXPLODE, packet),
            );
        }
    }

    fn blast_impulses(
        &mut self,
        dim: &str,
        owner: Option<EntityId>,
        center: Vec3,
        radius: f32,
        wind: bool,
    ) -> HashMap<EntityId, Vec3> {
        let mut players = HashMap::new();
        let Some(world) = self.dimensions.get(dim) else {
            return players;
        };
        let mut cache = BlastBlocks::new(world.chunks.clone(), center);
        let range = f64::from(radius) * 2.;
        let mut targets = Vec::new();
        for (ident, tf, col, living, player, mob, projectile, vehicle) in self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                Option<&LivingStats>,
                Option<&PlayerState>,
                Option<&MobCore>,
                Option<&ProjectileData>,
                Option<&VehicleData>,
            )>()
            .iter()
        {
            if ident.dimension != dim
                || living.is_some_and(|l| l.dead)
                || player.is_some_and(|p| p.game_mode == GameMode::Spectator)
            {
                continue;
            }
            let pos = tf.position;
            let distance = pos.distance_squared(center).sqrt() / range;
            if !distance.is_finite() || distance > 1. {
                continue;
            }
            if wind && player.is_some_and(|p| p.flying) {
                continue;
            }
            let impact = (1. - distance) * exposure(&mut cache, col.bounding_box(pos), center);
            let damage = ((impact * impact + impact) * 7. * f64::from(radius) + 1.) as f32;
            let eye_height = match ident.kind {
                EntityKind::Player => player.map_or(col.height * 0.85, |p| p.eye_height()),
                EntityKind::Mob => mob.map_or(col.height * 0.85, |m| {
                    let base = m.mob_kind.dimensions().1;
                    if base > 0.0 {
                        m.mob_kind.eye_height() * (col.height / base)
                    } else {
                        col.height * 0.85
                    }
                }),
                EntityKind::Item => 0.2125,
                EntityKind::ExperienceOrb => 0.425,
                EntityKind::Projectile => {
                    projectile.map_or(col.height * 0.85, |p| p.kind.eye_height())
                }
                EntityKind::Vehicle => vehicle.map_or(col.height * 0.85, |v| v.kind.eye_height()),
                EntityKind::FallingBlock => col.height * 0.85,
                // PrimedTnt uses its feet position for the blast direction.
                EntityKind::PrimedTnt => 0.0,
            };
            let origin_y = pos.y + eye_height;
            let mut delta = Vec3::new(pos.x - center.x, origin_y - center.y, pos.z - center.z);
            let resistance = player.map_or(0., |p| {
                let level = crate::entity::combat::blast_protection(p.inventory.slots());
                f64::from(0.15_f32 * f32::from(level)).min(1.)
            });
            let length = delta.length_squared().sqrt();
            let scale = if length < 1e-5 {
                0.
            } else {
                let multiplier = if wind { f64::from(1.22_f32) } else { 1. };
                impact * multiplier * (1. - resistance) / length
            };
            delta.x *= scale;
            delta.y *= scale;
            delta.z *= scale;
            if player.is_some_and(|p| !(p.game_mode == GameMode::Creative && p.flying)) {
                players.insert(ident.id, delta);
            }
            targets.push((
                ident.id,
                (living.is_some() && !wind).then_some(damage),
                delta,
            ));
        }
        // The caller supplies damage attribution (e.g. TNT owner), not the
        // already removed explosive entity. The owner can be hit too.
        for (id, damage, delta) in targets {
            if let Some(damage) = damage
                && self.hurt_outcome(id, owner, DamageKind::Explosion, damage)
                    == super::combat::DamageOutcome::Cancelled
            {
                players.remove(&id);
                continue;
            }
            if let Some(mut v) = self.entities.get_comp_mut::<Velocity>(id) {
                v.x += delta.x;
                v.y += delta.y;
                v.z += delta.z;
            }
        }
        players
    }
}
