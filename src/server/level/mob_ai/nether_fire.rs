//! BlazeAttackGoal and GhastShootFireballGoal count running goal ticks, not world time.
use super::*;
use crate::entity::components::FireballState;

impl FireballState {
    fn blaze_step(&mut self, distance: f64, visible: bool, range: f64) -> Option<i32> {
        self.timer = self.timer.saturating_sub(1);
        self.unseen = if visible {
            0
        } else {
            self.unseen.saturating_add(1)
        };
        if !visible || distance >= range * range || self.timer > 0 {
            return None;
        }
        if distance < 4. {
            self.timer = 20;
            return Some(0);
        }
        self.burst += 1;
        match self.burst {
            1 => {
                self.timer = 60;
                self.charged = true;
            }
            2..=4 => {
                self.timer = 6;
                return Some(1018);
            }
            _ => {
                self.timer = 100;
                self.burst = 0;
                self.charged = false;
            }
        }
        None
    }
    fn ghast_step(&mut self, visible: bool) -> Option<i32> {
        let mut event = None;
        if visible {
            self.timer += 1;
            if self.timer == 10 {
                event = Some(1015);
            }
            if self.timer == 20 {
                self.timer = -40;
                event = Some(1016);
            }
        } else if self.timer > 0 {
            self.timer -= 1;
        }
        self.charged = self.timer > 10;
        event
    }
}

impl ServerLevel {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tick_nether_fire(
        &mut self,
        id: EntityId,
        body: NavigationBody,
        dim: &str,
        pos: Vec3,
        eye: Vec3,
        target: Option<(EntityId, Vec3)>,
        range: f64,
        cache: &mut OwnedChunkReadCache,
        rng: &mut LegacyRandomSource,
        melee: &mut Vec<(EntityId, EntityId, f32)>,
        shots: &mut Vec<RangedShot>,
    ) -> bool {
        let Some(mut s) = self.entities.get_comp::<FireballState>(id).map(|v| *v) else {
            return false;
        };
        let ghast = body.kind == MobKind::Ghast;
        let was_charged = s.charged;
        if ghast {
            if self.mob_is_goal_running(id, MobGoal::GhastFloat)
                && s.destination
                    .is_none_or(|d| !(1.0..=3600.0).contains(&pos.distance_squared(d)))
            {
                let mut offset = || f64::from(rng.next_f32() * 2. - 1.) * 16.;
                s.destination = (0..64).find_map(|_| {
                    let p = Vec3::new(pos.x + offset(), pos.y + offset(), pos.z + offset());
                    (s.home.is_none_or(|(h, r)| {
                        p.distance_squared(Vec3::new(
                            h.x as f64 + 0.5,
                            h.y as f64 + 0.5,
                            h.z as f64 + 0.5,
                        )) < f64::from(r).powi(2)
                    }) && cache.is_loaded(p.block_pos().chunk_pos())
                        && cache.get_block(p.block_pos()) == 0)
                        .then_some(p)
                });
            }
            if let Some(dest) = s.destination {
                if s.float_ticks == 0 {
                    s.float_ticks = 1 + rng.next_u32_bounded(5) as u8;
                    let length = pos.distance_squared(dest).sqrt().max(1e-6);
                    let d = Vec3::new(
                        (dest.x - pos.x) / length,
                        (dest.y - pos.y) / length,
                        (dest.z - pos.z) / length,
                    );
                    if (1..=(length * 2.).ceil() as i32).all(|step| {
                        let t = (f64::from(step) * 0.5).min(length);
                        mob_body_clear_at_cached(
                            cache,
                            body,
                            Vec3::new(pos.x + d.x * t, pos.y + d.y * t, pos.z + d.z * t),
                        )
                    }) {
                        if let Some(mut v) = self.entities.get_comp_mut::<Velocity>(id) {
                            v.0.x += d.x * 0.1;
                            v.0.y += d.y * 0.1;
                            v.0.z += d.z * 0.1;
                        }
                    } else {
                        s.destination = None;
                    }
                } else {
                    s.float_ticks -= 1;
                }
            }
            if self.mob_is_goal_running(id, MobGoal::GhastLook) {
                let dir = target
                    .filter(|(_, p)| pos.distance_squared(*p) < 4096.)
                    .map(|(_, p)| Vec3::new(p.x - pos.x, 0., p.z - pos.z))
                    .or_else(|| self.entity_velocity(id));
                if let Some(d) = dir
                    && let Some(mut tf) = self.entities.get_comp_mut::<Transform>(id)
                {
                    tf.yaw = -d.x.atan2(d.z).to_degrees() as f32;
                    tf.dirty = true;
                }
            }
        } else {
            if s.height_ticks == 0 {
                s.height_ticks = 100;
                s.height_offset = 0.5 + (rng.next_f64() - rng.next_f64()) * 6.891;
            }
            s.height_ticks -= 1;
            if let Some((tid, to)) = target
                && self.target_eye(tid, to).y > eye.y + s.height_offset
                && let Some(mut v) = self.entities.get_comp_mut::<Velocity>(id)
            {
                v.0.y += (0.3 - v.0.y) * 0.3;
            }
        }
        let running = self.mob_is_goal_running(
            id,
            if ghast {
                MobGoal::GhastShoot
            } else {
                MobGoal::BlazeAttack
            },
        );
        let mut hold = false;
        if let Some((tid, to)) = target.filter(|_| running) {
            let dist = pos.distance_squared(to);
            let target_eye = self.target_eye(tid, to);
            let visible = mob_has_line_of_sight_cached(cache, eye, target_eye);
            let event = if ghast {
                s.ghast_step(visible && dist < 4096.)
            } else {
                hold = visible && dist >= 4. && dist < range * range;
                if hold && let Some(mut nav) = self.entities.get_comp_mut::<MobNavigation>(id) {
                    nav.stop();
                }
                s.blaze_step(dist, visible, range)
            };
            if let Some(code) = event {
                if code == 0 {
                    melee.push((id, tid, body.kind.attack_damage()));
                } else {
                    self.broadcast_within_range_in_dimension(
                        dim,
                        pos,
                        -1,
                        64. * 64.,
                        OutboundPacket::new(
                            ids::PLAY_CB_LEVEL_EVENT,
                            crate::protocol::packets::encode_level_event(
                                code,
                                pos.block_pos(),
                                0,
                                false,
                            ),
                        ),
                    );
                    if code != 1015 {
                        let mid = pos.y + body.collider.height * 0.5;
                        let target_y = to.y
                            + self
                                .entities
                                .get_comp::<Collider>(tid)
                                .map_or(0.9, |c| c.height * 0.5);
                        let mut origin = Vec3::new(pos.x, mid + 0.5, pos.z);
                        let mut d = Vec3::new(to.x - pos.x, target_y - mid, to.z - pos.z);
                        if ghast {
                            let scale = 4. / d.x.hypot(d.z).max(1e-6);
                            origin.x += d.x * scale;
                            origin.z += d.z * scale;
                            d = Vec3::new(to.x - origin.x, target_y - origin.y, to.z - origin.z);
                        } else {
                            let spread = dist.sqrt().sqrt() * 0.5 * 2.297;
                            d.x += (rng.next_f64() - rng.next_f64()) * spread;
                            d.z += (rng.next_f64() - rng.next_f64()) * spread;
                        }
                        let k = 0.1 / d.length_squared().sqrt().max(1e-6);
                        shots.push((
                            dim.to_owned(),
                            id,
                            origin,
                            Vec3::new(k * d.x, k * d.y, k * d.z),
                            if ghast {
                                ProjectileKind::LargeFireball
                            } else {
                                ProjectileKind::SmallFireball
                            },
                            None,
                        ));
                    }
                }
            }
        } else {
            s.charged = false;
            s.burst = 0;
            s.unseen = 0;
            if ghast {
                s.timer = 0;
            }
        }
        if was_charged != s.charged {
            self.marine_sync(id, s.metadata(body.kind));
        }
        if let Some(mut slot) = self.entities.get_comp_mut::<FireballState>(id) {
            *slot = s;
        }
        hold
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a8_fireball_sight_and_cooldowns() {
        let mut s = FireballState::default();
        for _ in 0..12 {
            s.ghast_step(true);
        }
        assert!(s.charged);
        for _ in 0..2 {
            s.ghast_step(false);
        }
        assert!(!s.charged);
        assert_eq!(s.timer, 10);
        for _ in 0..10 {
            s.ghast_step(true);
        }
        assert_eq!(s.timer, -40);
        s.ghast_step(false);
        assert_eq!(s.timer, -40);
        let mut b = FireballState::default();
        for _ in 0..79 {
            b.blaze_step(64., true, 48.);
        }
        assert!(!b.charged);
        assert_eq!(b.timer, 100);
        for _ in 0..100 {
            assert_eq!(b.blaze_step(1., false, 48.), None);
        }
        assert_eq!(b.blaze_step(1., true, 48.), Some(0));
        assert_eq!(b.timer, 20);
    }
}
