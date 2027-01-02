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
}
