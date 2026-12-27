//! Validate client motion while leaving teleports and server-authored moves independent.
use super::{ServerLevel, world_sim::DimChunkCache};
use crate::core::{ChunkPos, Vec3};
use crate::entity::physics::{CollisionContext, body_fluid, contact, has_new_block_collision};
use crate::entity::{Collider, EntityId, EntityIdentity, GameMode, PlayerState};

pub(super) struct Contact {
    pub grounded: bool,
    pub water: bool,
    pub reset_fall: bool,
    pub surface: &'static str,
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

impl crate::entity::MovementWindow {
    fn account(
        &mut self,
        tick: u64,
        from: Vec3,
        to: Vec3,
        rotated: bool,
        now: std::time::Instant,
    ) -> (f64, u32) {
        if self.tick != tick {
            self.tick = tick;
            self.origin = from;
            self.packets = 0;
        }
        // Like Paper, allow delayed client ticks to arrive in one server tick.
        // Preserve the sub-tick remainder across packets.
        let elapsed = (now.duration_since(self.clock).as_millis() / 50) as u64;
        self.clock += std::time::Duration::from_millis(elapsed * 50);
        self.allowance = self
            .allowance
            .saturating_add(u32::try_from(elapsed).unwrap_or(u32::MAX))
            .max(1);
        self.packets = self.packets.saturating_add(1);
        let count = if self.packets > self.allowance.max(5) {
            1
        } else {
            self.packets
        };
        // The authoritative transform is also the latest accepted position.
        let distance = self
            .origin
            .distance_squared(to)
            .max(from.distance_squared(to) - 1.);
        if distance > 0. || rotated {
            self.allowance -= 1;
        } else {
            self.allowance = 20;
        }
        (distance, count)
    }
}

impl ServerLevel {
    pub(super) fn within_move_budget(
        &mut self,
        id: EntityId,
        subject: EntityId,
        from: Vec3,
        to: Vec3,
        rotated: bool,
    ) -> bool {
        let vehicle = id != subject;
        if !vehicle && !self.tick_rate.runs_normally() {
            return true;
        }
        let velocity = self.entity_velocity(subject).unwrap_or(Vec3::ZERO);
        let Some((identity, player)) = self
            .entities
            .query_one_mut::<(&EntityIdentity, &mut PlayerState)>(id)
        else {
            return false;
        };
        if player.pending_teleport_id.is_some() {
            return false;
        }
        let now = std::time::Instant::now();
        let window = player
            .movement_window
            .get_or_insert(crate::entity::MovementWindow {
                tick: self.current_tick,
                subject,
                origin: from,
                packets: 0,
                allowance: 1,
                clock: now,
            });
        if window.subject != subject {
            window.subject = subject;
            window.origin = from;
        }
        let (distance, count) = window.account(self.current_tick, from, to, rotated, now);
        if !vehicle && player.sleeping_pos.is_some() {
            return distance <= 1.;
        }
        // These game rules govern only the player speed test, not vehicles,
        // collision checks or the packet accounting above.
        if !vehicle
            && self.dimensions.get(&identity.dimension).is_some_and(|dim| {
                dim.runtime.disable_player_movement_check
                    || (player.fall_flying && dim.runtime.disable_elytra_movement_check)
            })
        {
            return true;
        }
        // Paper scales in float precision before applying the double multiplier.
        let mut speed = if player.flying {
            player.ability_speeds.fly * 20.
        } else {
            player.ability_speeds.walk * 10.
        };
        if vehicle {
            speed *= 2.;
        }
        let base: f64 = if !vehicle && player.fall_flying {
            300.
        } else {
            100.
        };
        distance - velocity.length_squared()
            <= base.max((10.0 * f64::from(speed) * f64::from(count)).powi(2))
    }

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
        collider.height = player.body_height();
        let dim = self.entities.dimension(id)?;
        let mut chunks = DimChunkCache::new(&self.dimensions, &self.chunks);
        let cache = chunks.for_dim(&dim);
        if (from.x != to.x || from.z != to.z)
            && self.tick_rate.runs_normally()
            && self
                .dimensions
                .get(&dim)
                .is_some_and(|d| d.runtime.prevent_moving_into_unloaded_chunks)
            && !move_chunks_loaded(cache, collider, from, to)
        {
            return None;
        }
        let fall_distance = self.entities.living(id).map_or(0., |l| l.fall_distance);
        let context = CollisionContext::player(&player, fall_distance);
        let bypass = player.game_mode == GameMode::Spectator || player.riding_vehicle_id.is_some();
        // Creative and special impulses skip only the moved-wrongly check.
        let blocked = match player.game_mode {
            GameMode::Spectator => false,
            mode if mode == GameMode::Creative || player.post_impulse_grace_ticks > 0 => {
                has_new_block_collision(
                    context,
                    collider.bounding_box(from),
                    collider.bounding_box(to),
                    |p| cache.get_block(p),
                )
            }
            _ => !clear_path(
                context,
                cache,
                collider,
                from,
                to,
                0.6,
                self.entities.transform(id)?.on_ground,
            ),
        };
        if blocked {
            return None;
        }
        let feet = to.block_pos();
        let water = body_fluid(collider.bounding_box(to), |p| cache.get_block(p)).water();
        let grounded = if bypass || !cache.is_loaded(feet.chunk_pos()) {
            reported_ground
        } else {
            context
                .resolve(
                    collider.bounding_box(to),
                    Vec3::new(0., -1e-5, 0.),
                    0.,
                    false,
                    |p| cache.get_block(p),
                )
                .on_ground
        };
        // Player packets already contain client-simulated velocity effects.
        // Inspect the accepted movement for fall resets without moving the player twice.
        let mut motion = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
        let effects = contact::Sweep {
            from,
            to,
            requested: motion,
            collider,
            grounded,
            body: contact::Body::Living,
        }
        .inside(&mut motion, |p| cache.get_block(p));
        Some(Contact {
            surface: contact::surface(to, grounded, |p| cache.get_block(p)),
            grounded,
            water,
            reset_fall: bypass
                || contact::climbable(cache.get_block(feet))
                // Landing damage is evaluated before entityInside clears fall distance.
                || (!grounded && (effects.sliding || effects.stuck != crate::entity::physics::Stuck::Free))
                || player.flying
                || crate::entity::has_effect(&player.effects,"minecraft:slow_falling")
                || crate::entity::has_effect(&player.effects,"minecraft:levitation")
                || player.fall_flying
                || water
                || (grounded
                    && fall_distance + (from.y - to.y)
                        > crate::entity::physics::FALL_DAMAGE_THRESHOLD
                    && context
                        .landed_on_powder_snow(collider.bounding_box(to), |p| cache.get_block(p))),
        })
    }
}

/// Paper ServerLevel.areChunksLoadedForMove checks the swept box plus three
/// blocks on each horizontal side. Only consult the loaded-chunk cache.
pub(super) fn move_chunks_loaded(
    cache: &mut super::world_sim::ChunkReadCache<'_>,
    collider: Collider,
    from: Vec3,
    to: Vec3,
) -> bool {
    let range = |a: f64, b: f64| {
        let min = (a.min(b) - collider.half_width - 1e-7).floor() as i32 - 3;
        let max = (a.max(b) + collider.half_width + 1e-7).floor() as i32 + 3;
        (min >> 4)..=(max >> 4)
    };
    range(from.x, to.x).all(|x| range(from.z, to.z).all(|z| cache.is_loaded(ChunkPos::new(x, z))))
}

pub(super) fn clear_path(
    context: CollisionContext,
    cache: &mut super::world_sim::ChunkReadCache<'_>,
    collider: Collider,
    from: Vec3,
    to: Vec3,
    step_height: f64,
    mut grounded: bool,
) -> bool {
    if from == to {
        return true;
    }
    let start = collider.bounding_box(from);
    let end = collider.bounding_box(to);
    let delta = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
    let delta = context.edge_motion(start, delta, step_height, grounded, |p| cache.get_block(p));
    // Keep a normal packet in one axis-ordered sweep. Bound candidate volume
    // for long diagonals, carrying the resolved position into the next sweep.
    let parts = (delta.length_squared().sqrt() / 10.).ceil().max(1.) as i32;
    let n = f64::from(parts);
    let step = Vec3::new(delta.x / n, delta.y / n, delta.z / n);
    let mut at = from;
    for _ in 0..parts {
        let hit = context.resolve(
            collider.bounding_box(at),
            step,
            step_height,
            grounded,
            |p| cache.get_block(p),
        );
        at = Vec3::new(at.x + hit.delta.x, at.y + hit.delta.y, at.z + hit.delta.z);
        grounded = hit.on_ground || (grounded && step.y == 0.);
    }
    // Paper's moved-wrongly threshold is squared horizontal error. Retain a
    // vertical guard against skipping an entire floor or ceiling in one packet.
    let horizontal = (to.x - at.x).powi(2) + (to.z - at.z).powi(2);
    horizontal <= 0.0625
        && (to.y - at.y).abs() <= step_height.max(0.5) + 1e-5
        && !has_new_block_collision(context, start, end, |p| cache.get_block(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::MovementWindow;
    use std::time::{Duration, Instant};

    #[test]
    fn delayed_packets_get_credit_but_each_server_tick_starts_a_new_origin() {
        let clock = Instant::now();
        let mut window = MovementWindow {
            tick: 1,
            subject: 1,
            origin: Vec3::ZERO,
            packets: 0,
            allowance: 1,
            clock,
        };
        let now = clock + Duration::from_millis(550);
        for i in 1..=6 {
            let from = Vec3::new(f64::from(i - 1), 0., 0.);
            let to = Vec3::new(f64::from(i), 0., 0.);
            assert_eq!(
                window.account(1, from, to, false, now),
                (to.length_squared(), i)
            );
        }
        let from = Vec3::new(6., 0., 0.);
        assert_eq!(
            window.account(2, from, Vec3::new(7., 0., 0.), false, now),
            (1., 1)
        );
        assert_eq!(window.account(3, from, from, false, now), (0., 1));
        assert_eq!(window.allowance, 20);
    }
}
