use super::*;

impl ServerLevel {
    pub(super) fn stop_guardian_attack(&mut self, id: EntityId) {
        if let Some(mut c) = self.entities.get_comp_mut::<MobCombatTarget>(id) {
            c.target_entity = None;
            c.target_selector
                .stop_flag(TargetGoal::registrations(MobKind::Guardian), GOAL_TARGET);
        }
        if let Some(mut g) = self.entities.get_comp_mut::<GuardianState>(id) {
            g.force_stroll = true;
        }
    }
    pub(super) fn elder_tick(&mut self, id: EntityId, dim: &str, pos: Vec3) {
        let Some(mut g) = self.entities.get_comp_mut::<GuardianState>(id) else {
            return;
        };
        g.home.get_or_insert(pos.block_pos());
        let pulse = g
            .age
            .wrapping_add(1)
            .wrapping_add(id as u32)
            .is_multiple_of(1200);
        drop(g);
        if !pulse {
            return;
        }
        let name = "minecraft:mining_fatigue";
        let Some(effect) = crate::core::GameplayTables::global().mob_effect_id(name) else {
            return;
        };
        let players: Vec<_> = self
            .entities
            .query::<(&EntityIdentity, &PlayerState, &Transform)>()
            .iter()
            .filter(|(e, p, t)| {
                e.dimension == dim
                    && matches!(p.game_mode, GameMode::Survival | GameMode::Adventure)
                    && pos.distance_squared(t.position) < 2500.
                    && !self.ai_allies(id, e.id)
                    && !p.effects.iter().any(|a| {
                        a.effect_id == effect
                            && a.amplifier >= 2
                            && (a.duration < 0 || a.duration >= 1200)
                    })
            })
            .map(|(e, _, _)| e.id)
            .collect();
        for player in players {
            self.apply_effect(player, name, 6000, 2);
            self.send_to(
                player,
                OutboundPacket::new(
                    ids::PLAY_CB_GAME_EVENT,
                    crate::protocol::packets::encode_game_event(10, 1.),
                ),
            );
        }
    }
}

impl GuardianState {
    pub(super) fn steer(
        &mut self,
        id: EntityId,
        tf: &mut Transform,
        controls: &mut MobControls,
        done: bool,
        velocity: &mut Velocity,
        speed: f64,
    ) -> Vec3 {
        self.age = self.age.wrapping_add(1);
        let m = &controls.move_control;
        let p = tf.position;
        let delta = Vec3::new(m.wanted.x - p.x, m.wanted.y - p.y, m.wanted.z - p.z);
        let length = delta.length_squared().sqrt();
        self.moving =
            !done && m.operation == crate::entity::ai::MoveOperation::MoveTo && length > 1e-6;
        if !self.moving {
            self.speed = 0.;
            return Vec3::ZERO;
        }
        tf.yaw = crate::entity::ai::rotlerp(
            tf.yaw,
            delta.z.atan2(delta.x).to_degrees() as f32 - 90.,
            90.,
        );
        controls.body_yaw = tf.yaw;
        self.speed += (speed * m.speed_modifier - self.speed) * 0.125;
        let phase = f64::from(self.age) + f64::from(id);
        let push = (phase * 0.5).sin() * 0.05;
        let (sin, cos) = f64::from(tf.yaw).to_radians().sin_cos();
        velocity.0.x += push * cos;
        velocity.0.z += push * sin;
        velocity.0.y +=
            (phase * 0.75).sin() * 0.0125 * (sin + cos) + self.speed * delta.y / length * 0.1;
        Vec3::new(-sin * self.speed, 0., cos * self.speed)
    }
}
