//! Paper `Camel`, `CamelAi`, and `CamelHusk` behaviors, sitting/standing transitions, and dashing.
use super::*;
use crate::entity::{
    MoveIntent,
    components::{CamelState, Leashable, MobMount},
};
use crate::protocol::entity_data::{
    DATA_POSE, EntityDataValue, POSE_SITTING, POSE_STANDING, encode_set_equipment,
};
use crate::protocol::packets::ids;
use crate::server::level::OutboundPacket;
use crate::server::level::Velocity;
use MemoryModuleType as Mem;

fn camel_sound_name(kind: MobKind, suffix: &str) -> String {
    let base = if kind == crate::entity::ai::CAMEL_HUSK {
        "camel_husk"
    } else {
        "camel"
    };
    format!("minecraft:entity.{base}.{suffix}")
}

fn camel_collider(baby: bool, sitting: bool) -> Collider {
    match (baby, sitting) {
        (true, true) => Collider::new(0.475, 0.425),
        (true, false) => Collider::new(0.475, 1.4),
        (false, true) => Collider::new(0.85, 0.945),
        (false, false) => Collider::new(0.85, 2.375),
    }
}

impl ServerLevel {
    pub(in crate::server::level) fn camel_is_mob_controlled(&self, id: EntityId) -> bool {
        self.mob_kind(id) == Some(crate::entity::ai::CAMEL_HUSK)
            && self
                .entities
                .get_comp::<MobMount>(id)
                .and_then(|m| m.passenger_id)
                .is_some_and(|pid| self.entities.get_comp::<MobCore>(pid).is_some())
    }

    pub(in crate::server::level) fn camel_refuses_to_move(&self, id: EntityId) -> bool {
        let now = self.current_tick as i64;
        self.entities
            .get_comp::<CamelState>(id)
            .is_some_and(|c| c.refuse_to_move(now))
    }

    fn camel_sync_pose(&mut self, id: EntityId, sitting: bool, last_pose_tick: i64) {
        let baby = self.mob_is_baby(id).unwrap_or(false);
        if let Some(mut col) = self.entities.get_comp_mut::<Collider>(id) {
            *col = camel_collider(baby, sitting);
        }
        self.marine_sync(
            id,
            (
                DATA_POSE,
                EntityDataValue::Pose(if sitting { POSE_SITTING } else { POSE_STANDING }),
            ),
        );
        self.marine_sync(id, (20, EntityDataValue::VarLong(last_pose_tick)));
    }

    pub(in crate::server::level) fn camel_sit_down(&mut self, id: EntityId) {
        let now = self.current_tick as i64;
        let Some(kind) = self.mob_kind(id) else {
            return;
        };
        let Some(tick) = self
            .entities
            .get_comp_mut::<CamelState>(id)
            .and_then(|mut c| {
                if c.is_sitting() {
                    return None;
                }
                c.sit_down(now);
                Some(c.last_pose_tick)
            })
        else {
            return;
        };
        self.camel_sync_pose(id, true, tick);
        if let Some(pos) = self.entity_position(id) {
            let dim = self.entity_dimension(id);
            self.creeper_sound(&dim, pos, &camel_sound_name(kind, "sit"), 1.0);
        }
    }

    pub(in crate::server::level) fn camel_stand_up(&mut self, id: EntityId) {
        let now = self.current_tick as i64;
        let Some(kind) = self.mob_kind(id) else {
            return;
        };
        let Some(tick) = self
            .entities
            .get_comp_mut::<CamelState>(id)
            .and_then(|mut c| {
                if !c.is_sitting() {
                    return None;
                }
                c.stand_up(now);
                Some(c.last_pose_tick)
            })
        else {
            return;
        };
        self.camel_sync_pose(id, false, tick);
        if let Some(pos) = self.entity_position(id) {
            let dim = self.entity_dimension(id);
            self.creeper_sound(&dim, pos, &camel_sound_name(kind, "stand"), 1.0);
        }
    }

    pub(in crate::server::level) fn camel_stand_up_instantly(&mut self, id: EntityId) {
        let now = self.current_tick as i64;
        let Some(tick) = self.entities.get_comp_mut::<CamelState>(id).map(|mut c| {
            c.stand_up_instantly(now);
            c.last_pose_tick
        }) else {
            return;
        };
        self.camel_sync_pose(id, false, tick);
    }

    pub(in crate::server::level) fn tick_camel(&mut self, id: EntityId) {
        let now = self.current_tick as i64;
        let Some(kind) = self.mob_kind(id) else {
            return;
        };
        let dim = self.entity_dimension(id);
        let Some((pos, on_ground, bb, is_passenger)) = self
            .entities
            .query_one::<(&Transform, &Collider, Option<&MobMount>)>(id)
            .get()
            .ok()
            .map(|(tf, col, m)| {
                (
                    tf.position,
                    tf.on_ground,
                    col.bounding_box(tf.position),
                    m.is_some_and(|m| m.vehicle_id.is_some()),
                )
            })
        else {
            return;
        };
        let fluid = crate::entity::physics::body_fluid(bb, |p| self.get_world_block_sync(&dim, p));
        let in_water = fluid.water();
        let in_liquid = !matches!(fluid, crate::entity::physics::Fluid::Dry);
        let mut stop_dash = false;
        let mut dash_ready = false;
        let mut stand_water = false;
        let mut refuse = false;
        if let Some(mut c) = self.entities.get_comp_mut::<CamelState>(id) {
            if c.dashing && c.dash_cooldown < 50 && (on_ground || in_liquid || is_passenger) {
                c.dashing = false;
                stop_dash = true;
            }
            if c.dash_cooldown > 0 {
                c.dash_cooldown -= 1;
                if c.dash_cooldown == 0 {
                    dash_ready = true;
                }
            }
            if c.is_sitting() && in_water {
                stand_water = true;
            }
            refuse = !stand_water && c.refuse_to_move(now);
        }
        if stop_dash {
            self.marine_sync(id, (19, EntityDataValue::Boolean(false)));
        }
        if dash_ready {
            self.creeper_sound(&dim, pos, &camel_sound_name(kind, "dash_ready"), 1.0);
        }
        if stand_water {
            self.camel_stand_up_instantly(id);
        } else if refuse
            && on_ground
            && let Some((vel, intent)) = self
                .entities
                .query_one_mut::<(&mut Velocity, &mut MoveIntent)>(id)
        {
            vel.0.x = 0.0;
            vel.0.z = 0.0;
            intent.velocity.x = 0.0;
            intent.velocity.z = 0.0;
            intent.jump = false;
        }
    }

    pub(in crate::server::level) fn steer_camel(
        &mut self,
        id: EntityId,
        kind: MobKind,
        passenger_id: EntityId,
        yaw: f32,
        pitch: f32,
    ) {
        let now = self.current_tick as i64;
        let sprinting = self
            .with_player(passenger_id, |p| p.sprinting)
            .unwrap_or(false);
        let Some((sitting, in_transition, input)) = self
            .entities
            .get_comp::<CamelState>(id)
            .map(|c| (c.is_sitting(), c.is_in_pose_transition(now), c.input))
        else {
            return;
        };
        if input & 1 != 0 && sitting && !in_transition {
            self.camel_stand_up(id);
        }
        if self.camel_refuses_to_move(id) {
            if let Some((intent, c)) = self
                .entities
                .query_one_mut::<(&mut MoveIntent, &mut CamelState)>(id)
            {
                intent.velocity = Vec3::ZERO;
                intent.jump = false;
                c.jump = 0.0;
            }
            return;
        }
        let dim = self.entity_dimension(id);
        let mut dashed_pos = None;
        if let Some((tf, vel, intent, c)) = self.entities.query_one_mut::<(
            &mut Transform,
            &mut Velocity,
            &mut MoveIntent,
            &mut CamelState,
        )>(id)
        {
            let speed = kind.move_speed()
                + if sprinting && c.dash_cooldown == 0 {
                    0.1
                } else {
                    0.0
                };
            let rad = f64::from(yaw).to_radians();
            let axis = |mask: u8| f64::from(u8::from(c.input & mask != 0));
            let x = (axis(4) - axis(8)) * 0.5 * speed;
            let z = (axis(1) - axis(2)) * speed;
            let z = if z < 0.0 { z * 0.25 } else { z };
            tf.yaw = yaw;
            tf.pitch = pitch * 0.5;
            tf.dirty = true;
            intent.velocity = Vec3::new(
                x * rad.cos() - z * rad.sin(),
                0.0,
                z * rad.cos() + x * rad.sin(),
            );
            intent.jump = false;
            let amount = std::mem::take(&mut c.jump);
            if amount > 0.0 && tf.on_ground && c.dash_cooldown == 0 {
                let horiz = 22.2222 * f64::from(amount) * kind.move_speed();
                let vert = 1.4285 * f64::from(amount) * 0.42;
                vel.0.x += -rad.sin() * horiz;
                vel.0.y += vert;
                vel.0.z += rad.cos() * horiz;
                tf.on_ground = false;
                c.dash_cooldown = 55;
                c.dashing = true;
                dashed_pos = Some(tf.position);
            }
        }
        if let Some(pos) = dashed_pos {
            self.marine_sync(id, (19, EntityDataValue::Boolean(true)));
            self.creeper_sound(&dim, pos, &camel_sound_name(kind, "dash"), 1.0);
        }
    }

    pub(in crate::server::level) fn interact_camel(
        &mut self,
        player: EntityId,
        id: EntityId,
        kind: MobKind,
        hand: i32,
        held: Option<(usize, u32)>,
    ) -> bool {
        if !matches!(hand, 0 | 1) || !self.can_act(player) || !self.in_interaction_range(player, id)
        {
            return true;
        }
        if kind == crate::entity::ai::CAMEL_HUSK
            && let Some(mut core) = self.entities.get_comp_mut::<MobCore>(id)
        {
            core.persistence_required = true;
        }
        let item_name = held
            .and_then(|(_, item_id)| GameRegistries::global().items.get_key_by_id(item_id))
            .map(ToString::to_string);
        let name = item_name.as_deref().unwrap_or_default();
        if name == "minecraft:lead" {
            // CamelHusk cannot be leashed while controlled by a Mob jockey.
            return self.camel_is_mob_controlled(id);
        }
        let food_tag = if kind == crate::entity::ai::CAMEL_HUSK {
            "minecraft:camel_husk_food"
        } else {
            "minecraft:camel_food"
        };
        if let Some((slot, _)) = held
            && TagRegistry::global().has_item_tag(food_tag, name)
        {
            let mut used = false;
            if let Some((living, age)) = self
                .entities
                .query_one_mut::<(&mut LivingStats, &mut Ageable)>(id)
            {
                if living.health < living.max_health {
                    living.health = (living.health + 2.0).min(living.max_health);
                    used = true;
                }
                if kind == crate::entity::ai::CAMEL {
                    if age.age_ticks == 0 && age.love_ticks == 0 && !age.is_baby {
                        age.love_ticks = 600;
                        used = true;
                    } else if age.is_baby && !age.age_locked {
                        age.age_ticks = (age.age_ticks + 200).min(0);
                        age.is_baby = age.age_ticks < 0;
                        used = true;
                    }
                }
            }
            if used {
                self.consume_held_item(player, slot);
                if let Some(pos) = self.entity_position(id) {
                    let dim = self.entity_dimension(id);
                    self.creeper_sound(&dim, pos, &camel_sound_name(kind, "eat"), 1.0);
                }
            }
            return true;
        }
        if self.mob_is_baby(id) != Some(false) {
            return true;
        }
        let saddled = self
            .entities
            .get_comp::<CamelState>(id)
            .is_some_and(|c| c.saddle.is_some());
        if !saddled
            && name == "minecraft:saddle"
            && let Some((slot, _)) = held
            && let Some(mut stack) = self.with_player(player, |p| p.inventory.get(slot).clone())
        {
            stack.count = 1;
            if let Some(mut c) = self.entities.get_comp_mut::<CamelState>(id) {
                c.saddle = Some(stack.clone());
            }
            self.consume_held_item(player, slot);
            let dim = self.entity_dimension(id);
            self.broadcast_to_observers(
                &dim,
                id,
                false,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_EQUIPMENT,
                    encode_set_equipment(id, &[(7, stack)]),
                ),
            );
            if let Some(pos) = self.entity_position(id) {
                self.creeper_sound(&dim, pos, &camel_sound_name(kind, "saddle"), 1.0);
            }
            return true;
        }
        let passenger_count = self
            .entities
            .get_comp::<MobMount>(id)
            .map_or(0, |m| m.passenger_count());
        if passenger_count < 2 && self.with_player(player, |p| !p.sneaking) == Some(true) {
            self.mount_entity(player, id);
        }
        true
    }
}

impl BrainTickContext<'_> {
    pub(super) fn update_camel(&mut self, brain: &mut MobBrain, rng: &mut LegacyRandomSource) {
        let id = self.mob_id;
        let now = self.level.current_tick as i64;
        let Some((sitting, in_transition, pose_time, refuse)) =
            self.level.entities.get_comp::<CamelState>(id).map(|c| {
                (
                    c.is_sitting(),
                    c.is_in_pose_transition(now),
                    c.pose_time(now),
                    c.refuse_to_move(now),
                )
            })
        else {
            return;
        };
        let leashed = self
            .level
            .entities
            .get_comp::<Leashable>(id)
            .is_some_and(|l| l.leashed_to.is_some());
        let has_controller = self
            .level
            .entities
            .get_comp::<MobMount>(id)
            .and_then(|m| m.passenger_id)
            .is_some_and(|pid| {
                self.level.entities.get_comp::<MobCore>(pid).is_some()
                    || self
                        .level
                        .entities
                        .get_comp::<CamelState>(id)
                        .is_some_and(|c| c.saddle.is_some())
            });
        // CamelMoveControl stands a sitting camel up whenever a WalkTarget drives movement.
        if sitting
            && !in_transition
            && !leashed
            && (brain.has_memory_value(Mem::WalkTarget)
                || brain.has_memory_value(Mem::TemptingPlayer))
        {
            self.side_effects.camel_poses.push((id, false));
            return;
        }
        if refuse {
            self.stop_navigation();
        }
        // BabyFollowAdult for baby camels when standing.
        if !refuse
            && self.mob_kind == crate::entity::ai::CAMEL
            && !brain.has_memory_value(Mem::WalkTarget)
            && !brain.has_memory_value(Mem::IsPanicking)
            && self.level.mob_is_baby(id) == Some(true)
            && let Some(MemoryValue::Entity(parent)) = brain.get_memory(Mem::NearestVisibleAdult)
            && let Some(p_pos) = self.level.entity_position(*parent)
        {
            let d2 = self.mob_pos().distance_squared(p_pos);
            if (25.0..=256.0).contains(&d2) {
                brain.set_memory(
                    Mem::WalkTarget,
                    MemoryValue::WalkTarget(BrainWalkTarget {
                        target: BrainPositionTarget::Entity {
                            id: *parent,
                            track_eye: false,
                        },
                        speed_modifier: 2.5,
                        close_enough_dist: 4,
                    }),
                );
            }
        }
        // CamelAi.RandomSitting: after >= 400 ticks in current pose, toggle sit/stand when idle.
        if !self.is_in_water()
            && pose_time >= 400
            && !leashed
            && self.mob_on_ground()
            && !has_controller
            && !brain.has_memory_value(Mem::WalkTarget)
            && !brain.has_memory_value(Mem::TemptingPlayer)
            && !brain.has_memory_value(Mem::BreedTarget)
            && rng.next_u32_bounded(40) == 0
        {
            if sitting {
                self.side_effects.camel_poses.push((id, false));
            } else if !brain.has_memory_value(Mem::IsPanicking) {
                self.side_effects.camel_poses.push((id, true));
            }
        }
        brain.set_active_activity_to_first_valid(&[Activity::Idle]);
    }
}
