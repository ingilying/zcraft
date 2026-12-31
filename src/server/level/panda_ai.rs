//! Panda action flags, sit/eat handling, roll physics and sneeze resolution.
use super::{OutboundPacket, ServerLevel};
use crate::core::{GameplayTables, Vec3};
use crate::entity::ai::{MobGoal, PANDADATA};
use crate::entity::components::{
    PANDA_FLAG_ON_BACK, PANDA_FLAG_ROLL, PANDA_FLAG_SIT, PANDA_FLAG_SNEEZE, PandaState,
};
use crate::entity::{
    Ageable, EntityIdentity, HandEquipment, ItemEntityData, ItemStack, LivingStats, MobCore,
    Transform, Velocity,
};
use crate::protocol::packets::{encode_sound, ids};
use crate::world::noise::LegacyRandomSource;

pub(super) fn can_perform_action(state: &PandaState, thundering: bool) -> bool {
    state.can_perform_action() && !(state.is_worried() && thundering)
}

struct SoundCue {
    dim: String,
    pos: Vec3,
    name: &'static str,
    volume: f32,
}

impl ServerLevel {
    /// `Panda.afterSneeze`: 1/700 chance to drop a slime ball from the gift table.
    pub fn panda_sneeze_gift(&mut self, dim: &str, pos: Vec3) -> Option<crate::entity::EntityId> {
        let rng = self
            .target_random
            .get_or_insert_with(|| LegacyRandomSource::new(self.level_data.seed));
        if rng.next_u32_bounded(700) != 0 {
            return None;
        }
        let stack = ItemStack::from_name("minecraft:slime_ball", 1)?;
        self.spawn_item_entity_in(dim, stack, pos, 10)
    }

    pub(super) fn tick_pandas(&mut self) {
        let thundering = self.level_data.thundering;
        let mut sounds = Vec::new();
        let mut sneeze_done = Vec::new();
        let mut clear_held = Vec::new();
        {
            let rng = self
                .target_random
                .get_or_insert_with(|| LegacyRandomSource::new(self.level_data.seed));
            for (ident, panda, tf, vel, core, health, age, hand) in self
                .entities
                .query::<(
                    &EntityIdentity,
                    &mut PandaState,
                    &Transform,
                    &mut Velocity,
                    &MobCore,
                    &LivingStats,
                    Option<&Ageable>,
                    Option<&HandEquipment>,
                )>()
                .iter()
            {
                if health.dead || core.mob_kind != PANDADATA {
                    continue;
                }
                if panda.unhappy_counter > 0 {
                    if panda.unhappy_counter == 29 || panda.unhappy_counter == 14 {
                        sounds.push(SoundCue {
                            dim: ident.dimension.clone(),
                            pos: tf.position,
                            name: "minecraft:entity.panda.cant_breed",
                            volume: 1.0,
                        });
                    }
                    panda.unhappy_counter -= 1;
                }
                panda.ambient_timer -= 1;
                if panda.ambient_timer <= 0 {
                    let gene = panda.effective_gene();
                    let name = if gene == 6 {
                        "minecraft:entity.panda.aggressive_ambient"
                    } else if gene == 2 {
                        "minecraft:entity.panda.worried_ambient"
                    } else {
                        "minecraft:entity.panda.ambient"
                    };
                    sounds.push(SoundCue {
                        dim: ident.dimension.clone(),
                        pos: tf.position,
                        name,
                        volume: 0.8,
                    });
                    panda.ambient_timer = 120 + rng.next_u32_bounded(80) as i32;
                }
                if panda.is_sneezing() {
                    panda.sneeze_counter += 1;
                    if panda.sneeze_counter == 1 {
                        sounds.push(SoundCue {
                            dim: ident.dimension.clone(),
                            pos: tf.position,
                            name: "minecraft:entity.panda.pre_sneeze",
                            volume: 1.0,
                        });
                    }
                    if panda.sneeze_counter > 20 {
                        panda.set_flag(PANDA_FLAG_SNEEZE, false);
                        panda.sneeze_counter = 0;
                        sneeze_done.push((ident.id, ident.dimension.clone(), tf.position));
                    }
                }
                if panda.is_rolling() {
                    panda.roll_counter = panda.roll_counter.saturating_add(1);
                    if panda.roll_counter > 32 {
                        panda.set_flag(PANDA_FLAG_ROLL, false);
                    } else {
                        let baby = age.is_some_and(|a| a.is_baby);
                        if panda.roll_counter == 1 {
                            let angle = f64::from(tf.yaw).to_radians();
                            let mult = if baby { 0.1 } else { 0.2 };
                            panda.roll_dx = vel.0.x - angle.sin() * mult;
                            panda.roll_dz = vel.0.z + angle.cos() * mult;
                            vel.0 = Vec3::new(panda.roll_dx, vel.0.y + 0.27, panda.roll_dz);
                        } else if matches!(panda.roll_counter, 7 | 15 | 23) {
                            vel.0.y = if tf.on_ground { 0.27 } else { vel.0.y };
                            vel.0.x = 0.;
                            vel.0.z = 0.;
                        } else {
                            vel.0.x = panda.roll_dx;
                            vel.0.z = panda.roll_dz;
                        }
                    }
                } else {
                    panda.roll_counter = 0;
                }
                // Sitting pandas hold their bamboo/cake and eat after a short delay.
                if panda.is_sitting() {
                    let held = hand.is_some_and(|h| !h.main_hand.is_empty());
                    if !held {
                        panda.set_flag(PANDA_FLAG_SIT, false);
                        panda.eat_counter = 0;
                    } else {
                        if !panda.is_eating() && rng.next_u32_bounded(80) == 0 {
                            panda.eat_counter = 1;
                        }
                        if panda.is_eating() {
                            if panda.eat_counter > 80 && rng.next_u32_bounded(20) == 0 {
                                if panda.eat_counter > 100 {
                                    let edible = hand.is_some_and(|h| {
                                        let tag = crate::core::TagRegistry::global();
                                        crate::core::GameRegistries::global()
                                            .items
                                            .get_key_by_id(h.main_hand.item_id)
                                            .is_some_and(|key| {
                                                tag.has_tag(
                                                    "item",
                                                    "minecraft:panda_eats_from_ground",
                                                    &key.to_string(),
                                                )
                                            })
                                    });
                                    if edible {
                                        clear_held.push(ident.id);
                                        panda.set_flag(PANDA_FLAG_SIT, false);
                                    }
                                }
                                panda.eat_counter = 0;
                            } else {
                                panda.eat_counter += 1;
                            }
                        }
                    }
                } else {
                    panda.eat_counter = 0;
                }
                // Clear action flags whose goal is no longer running.
                let defs = crate::entity::ai::mob_goal_definitions(core.mob_kind);
                if panda.is_on_back()
                    && !core
                        .goal_selector
                        .is_running_in(defs, MobGoal::PandaLieOnBack)
                {
                    panda.set_flag(PANDA_FLAG_ON_BACK, false);
                }
                if panda.is_sitting()
                    && !can_perform_action(panda, thundering)
                    && panda.eat_counter == 0
                    && !core.goal_selector.is_running_in(defs, MobGoal::PandaSit)
                {
                    panda.set_flag(PANDA_FLAG_SIT, false);
                }
            }
        }
        // Sneeze completion: sound, 1/700 slime ball gift, and nearby adult jump.
        if !sneeze_done.is_empty() {
            for (_, dim, pos) in &sneeze_done {
                sounds.push(SoundCue {
                    dim: dim.clone(),
                    pos: *pos,
                    name: "minecraft:entity.panda.sneeze",
                    volume: 1.0,
                });
                self.panda_sneeze_gift(dim, *pos);
            }
        }
        let mut jumpers = Vec::new();
        if !sneeze_done.is_empty() {
            for (ident, tf, core, health, age, panda) in self
                .entities
                .query::<(
                    &EntityIdentity,
                    &Transform,
                    &MobCore,
                    &LivingStats,
                    Option<&Ageable>,
                    &PandaState,
                )>()
                .iter()
            {
                if health.dead
                    || core.mob_kind != PANDADATA
                    || age.is_some_and(|a| a.is_baby)
                    || !tf.on_ground
                    || !can_perform_action(panda, thundering)
                {
                    continue;
                }
                if sneeze_done.iter().any(|(_, dim, pos)| {
                    *dim == ident.dimension && pos.distance_squared(tf.position) <= 100.
                }) {
                    jumpers.push(ident.id);
                }
            }
        }
        for cue in sounds {
            let Some(event) = GameplayTables::global().sound_event_id(cue.name) else {
                continue;
            };
            let body = encode_sound(event, 0, cue.pos, cue.volume, 1.0, self.current_tick as i64);
            self.broadcast_within_range_in_dimension(
                &cue.dim,
                cue.pos,
                -1,
                256.,
                OutboundPacket::new(ids::PLAY_CB_SOUND, body),
            );
        }
        for id in jumpers {
            if let Some(mut vel) = self.entities.get_comp_mut::<Velocity>(id) {
                vel.0.y = vel.0.y.max(0.42);
            }
        }
        // Adult pandas pick up bamboo/cake from the ground into their main hand.
        let mut candidates = Vec::new();
        for (ident, tf, core, health, age, panda, hand) in self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &MobCore,
                &LivingStats,
                Option<&Ageable>,
                &PandaState,
                Option<&HandEquipment>,
            )>()
            .iter()
        {
            if health.dead
                || core.mob_kind != PANDADATA
                || age.is_some_and(|a| a.is_baby)
                || hand.is_some_and(|h| !h.main_hand.is_empty())
                || panda.is_on_back()
                || panda.is_rolling()
            {
                continue;
            }
            candidates.push((ident.id, ident.dimension.clone(), tf.position));
        }
        let mut pickups = Vec::new();
        let mut item_removed = Vec::new();
        if !candidates.is_empty() {
            for (ident, tf, item) in self
                .entities
                .query::<(&EntityIdentity, &Transform, &mut ItemEntityData)>()
                .iter()
            {
                if item.pickup_delay_ticks != 0 || item.stack.is_empty() {
                    continue;
                }
                let edible = crate::core::GameRegistries::global()
                    .items
                    .get_key_by_id(item.stack.item_id)
                    .is_some_and(|key| {
                        crate::core::TagRegistry::global().has_tag(
                            "item",
                            "minecraft:panda_eats_from_ground",
                            &key.to_string(),
                        )
                    });
                if !edible {
                    continue;
                }
                let Some((pid, _, _)) = candidates.iter().find(|(_, dim, pos)| {
                    *dim == ident.dimension && pos.distance_squared(tf.position) <= 2.25
                }) else {
                    continue;
                };
                pickups.push((*pid, ItemStack::new(item.stack.item_id, 1)));
                if item.stack.count > 1 {
                    item.stack.count -= 1;
                } else {
                    item_removed.push(ident.id);
                }
            }
        }
        for item_id in &item_removed {
            self.entities.queue_despawn(*item_id);
        }
        self.entities.flush_commands();
        for (id, stack) in pickups {
            self.set_mob_main_hand(id, stack);
        }
        for id in clear_held {
            if let Some(mut hand) = self.entities.get_comp_mut::<HandEquipment>(id) {
                hand.main_hand = ItemStack::empty();
            }
        }
    }
}
