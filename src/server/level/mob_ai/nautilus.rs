use super::*;
use crate::entity::{
    Activity, MemoryModuleType as Mem, MemoryValue as Value, MobBrain, components::NautilusState,
};

impl ServerLevel {
    pub(in crate::server::level) fn tick_nautilus(
        &mut self,
        id: EntityId,
        dim: &str,
        cache: &mut OwnedChunkReadCache,
        brain: &mut MobBrain,
        rng: &mut LegacyRandomSource,
        attacks: &mut Vec<(EntityId, EntityId, f32)>,
    ) {
        let Some((tf, core, col, age, mount)) =
            self.entities
                .query_one_mut::<(&Transform, &MobCore, &Collider, &Ageable, Option<&MobMount>)>(
                    id,
                )
        else {
            return;
        };
        let pos = tf.position;
        let bb = col.bounding_box(pos);
        let kind = core.mob_kind;
        let rider = mount.and_then(|m| m.passenger_id);
        let adult = !age.is_baby && age.love_ticks == 0;
        let wild = adult
            && self.mob_owner_uuid(id).flatten().is_none()
            && self.entity_in_water(id, pos, cache);
        let mut target = None;
        if wild
            && !brain.has_memory_value(Mem::ChargeCooldownTicks)
            && !brain.has_memory_value(Mem::TemptingPlayer)
            && !brain.has_memory_value(Mem::BreedTarget)
        {
            if let Some(Value::Entity(t)) = brain.get_memory(Mem::AttackTarget) {
                target = Some(*t);
            }
            if target.is_none()
                && let Some(Value::Uuid(uuid)) = brain.get_memory(Mem::AngryAt)
            {
                target = self
                    .entities
                    .query::<&EntityIdentity>()
                    .iter()
                    .find(|e| e.dimension == dim && e.uuid == *uuid)
                    .map(|e| e.id);
            }
            if target.is_none() && !brain.has_memory_value(Mem::AttackTargetCooldown) {
                brain.set_memory(
                    Mem::AttackTargetCooldown,
                    Value::Int(2400 + rng.next_u32_bounded(1201) as i32),
                );
                if rng.next_f32() >= 0.5
                    && let Some(Value::EntityList(near)) =
                        brain.get_memory(Mem::NearestVisibleLivingEntities)
                {
                    target = near.iter().copied().find(|&t| {
                        self.mob_kind(t).is_some_and(|k| {
                            crate::core::TagRegistry::global()
                                .has_entity_tag("minecraft:nautilus_hostiles", k.entity_type_name())
                        }) && self
                            .entities
                            .transform(t)
                            .is_some_and(|p| self.entity_in_water(t, p.position, cache))
                    });
                }
            }
        }
        let candidate = target
            .filter(|t| Some(*t) != rider && self.valid_mob_attack(id, *t))
            .and_then(|t| {
                let to = self.entities.transform(t)?.position;
                let col = *self.entities.get_comp::<Collider>(t)?;
                (pos.distance_squared(to) < 121.
                    && self.entity_in_water(t, to, cache)
                    && mob_has_line_of_sight_cached(cache, pos, to))
                .then_some((t, to, col.bounding_box(to)))
            });
        let mut active = None;
        if let Some((t, to, bounds)) = candidate {
            let speed = if kind == crate::entity::ai::NAUTILUS {
                0.6
            } else {
                0.5
            };
            let scale = speed / pos.distance_squared(to).sqrt().max(1e-6);
            let state = self
                .entities
                .query_one_mut::<&mut NautilusState>(id)
                .unwrap();
            let starting = state.charge.is_none();
            let (start, velocity) = *state.charge.get_or_insert_with(|| {
                (
                    pos,
                    Vec3::new(
                        (to.x - pos.x) * scale,
                        (to.y - pos.y) * scale,
                        (to.z - pos.z) * scale,
                    ),
                )
            });
            if starting {
                self.nautilus_dash_sound(kind, dim, pos, true, false);
            }
            if pos.distance_squared(start) < 144. {
                brain.erase_memory(Mem::WalkTarget);
                if let Some(mut nav) = self.entities.get_comp_mut::<MobNavigation>(id) {
                    nav.stop();
                }
                if let Some(mut v) = self.entities.get_comp_mut::<Velocity>(id) {
                    v.0 = velocity;
                }
                let hit = if bb.intersects(&bounds) {
                    Some(t)
                } else {
                    self.entities
                        .query::<(&EntityIdentity, &Transform, &Collider, &LivingStats)>()
                        .iter()
                        .find(|(e, tf, col, l)| {
                            e.id != id
                                && rider != Some(e.id)
                                && e.dimension == dim
                                && !l.dead
                                && bb.intersects(&col.bounding_box(tf.position))
                                && self.valid_mob_attack(id, e.id)
                        })
                        .map(|(e, _, _, _)| e.id)
                };
                if let Some(victim) = hit {
                    attacks.push((id, victim, kind.attack_damage()));
                } else {
                    active = Some(t);
                }
            }
        }
        if let Some(t) = active {
            brain.set_memory(Mem::AttackTarget, Value::Entity(t));
        } else {
            brain.erase_memory(Mem::AttackTarget);
            if self
                .entities
                .query_one_mut::<&mut NautilusState>(id)
                .is_some_and(|s| s.charge.take().is_some())
            {
                brain.set_memory(Mem::ChargeCooldownTicks, Value::Int(80));
            }
        }
        if let Some(mut combat) = self.entities.get_comp_mut::<MobCombatTarget>(id) {
            combat.target_entity = active;
        }
        brain.set_active_activity_to_first_valid(&[Activity::Fight, Activity::Idle]);
    }

    pub(super) fn steer_nautilus(&mut self, id: EntityId, kind: MobKind, yaw: f32, pitch: f32) {
        let dim = self.entity_dimension(id);
        let Some(bounds) = self
            .entities
            .query_one_mut::<(&Transform, &Collider)>(id)
            .map(|(tf, col)| col.bounding_box(tf.position))
        else {
            return;
        };
        let wet = body_fluid(bounds, |p| self.get_world_block_sync(&dim, p)).water();
        let Some((tf, vel, intent, state)) = self.entities.query_one_mut::<(
            &mut Transform,
            &mut Velocity,
            &mut MoveIntent,
            &mut NautilusState,
        )>(id) else {
            return;
        };
        tf.yaw += wrap_degrees(yaw - tf.yaw) * 0.5;
        tf.pitch = pitch * 0.5;
        tf.dirty = true;
        let axis = |m: u8| f64::from(u8::from(state.input & m != 0));
        let x = axis(4) - axis(8);
        let f = axis(1) - axis(2);
        let f = if f < 0. { f * 0.5 } else { f };
        let (sp, cp) = f64::from(pitch).to_radians().sin_cos();
        let (sy, cy) = f64::from(tf.yaw).to_radians().sin_cos();
        let scale = kind.move_speed() * if wet { 0.0325 } else { 0.02 } / x.hypot(f).max(1.);
        intent.velocity = Vec3::new(
            (x * cy - f * cp * sy) * scale,
            -sp * f * scale,
            (x * sy + f * cp * cy) * scale,
        );
        intent.jump = false;
        let pos = tf.position;
        let jump = std::mem::take(&mut state.jump);
        if jump > 0. && state.dash == 0 {
            state.dash = 40;
            let (sy, cy) = f64::from(yaw).to_radians().sin_cos();
            let boost = f64::from(jump) * kind.move_speed() * if wet { 1.2 } else { 0.5 };
            vel.0.x -= sy * cp * boost;
            vel.0.y -= sp * boost;
            vel.0.z += cy * cp * boost;
            self.marine_sync(id, (20, EntityDataValue::Boolean(true)));
            self.nautilus_dash_sound(kind, &dim, pos, wet, false);
        }
    }

    fn nautilus_dash_sound(&self, kind: MobKind, dim: &str, pos: Vec3, wet: bool, ready: bool) {
        let species = kind.entity_type_name().trim_start_matches("minecraft:");
        self.creeper_sound(
            dim,
            pos,
            &format!(
                "minecraft:entity.{species}.dash{}{}",
                if ready { "_ready" } else { "" },
                if wet { "" } else { "_land" }
            ),
            1.,
        );
    }
    pub(super) fn tick_nautilus_rider(&mut self, id: EntityId) {
        let rider = self
            .entities
            .get_comp::<MobMount>(id)
            .and_then(|m| m.passenger_id);
        let Some(state) = self.entities.query_one_mut::<&mut NautilusState>(id) else {
            return;
        };
        if state.dash > 0 {
            state.dash -= 1;
            let left = state.dash;
            if left == 0
                && let Some(kind) = self.mob_kind(id)
                && let Some(pos) = self.entity_position(id)
            {
                let dim = self.entity_dimension(id);
                let wet = crate::world::BlockPathTypeTable::global()
                    .type_id(self.get_world_block_sync(&dim, pos.block_pos()))
                    == path_type::WATER;
                self.nautilus_dash_sound(kind, &dim, pos, wet, true);
            } else if left == 33 {
                self.marine_sync(id, (20, EntityDataValue::Boolean(false)));
            }
        }
        if let Some(pid) = rider
            && self.entities.player(pid).is_some()
            && (self.current_tick.is_multiple_of(40)
                || !self.has_effect(pid, "minecraft:breath_of_the_nautilus"))
        {
            self.apply_effect(pid, "minecraft:breath_of_the_nautilus", 60, 0);
        }
    }
}
