//! Panda action flags, sit/eat handling, roll physics and sneeze resolution.
use super::ServerLevel;
use crate::entity::ai::{MobGoal, PANDADATA};
use crate::entity::components::{
    PANDA_FLAG_ON_BACK, PANDA_FLAG_ROLL, PANDA_FLAG_SIT, PANDA_FLAG_SNEEZE, PandaState,
};
use crate::entity::{
    Ageable, EntityIdentity, HandEquipment, ItemStack, LivingStats, MobCore, Transform, Velocity,
};
use crate::world::noise::LegacyRandomSource;

pub(super) fn can_perform_action(state: &PandaState, thundering: bool) -> bool {
    state.can_perform_action() && !(state.is_worried() && thundering)
}

impl ServerLevel {
    pub(super) fn tick_pandas(&mut self) {
        let thundering = self.level_data.thundering;
        let rng = self
            .target_random
            .get_or_insert_with(|| LegacyRandomSource::new(self.level_data.seed));
        let mut clear_held = Vec::new();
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
                panda.unhappy_counter -= 1;
            }
            if panda.is_sneezing() {
                panda.sneeze_counter += 1;
                if panda.sneeze_counter > 20 {
                    panda.set_flag(PANDA_FLAG_SNEEZE, false);
                    panda.sneeze_counter = 0;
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
                        vel.0 =
                            crate::core::Vec3::new(panda.roll_dx, vel.0.y + 0.27, panda.roll_dz);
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
        for id in clear_held {
            if let Some(mut hand) = self.entities.get_comp_mut::<HandEquipment>(id) {
                hand.main_hand = ItemStack::empty();
            }
        }
    }
}
