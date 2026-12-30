use crate::entity::{
    ActiveEffect, EntityId, EntityIdentity, EntityStore, GameMode, ItemStack, LivingStats,
    PlayerState, Transform, hunger,
};

/// Effects are committed by the level in gameplay order after the query is released.
#[derive(Default)]
pub(in crate::server::level) struct SurvivalEffects {
    pub health_packets: Vec<(EntityId, Vec<u8>)>,
    pub expired_effects: Vec<(EntityId, u32)>,
    pub pose_updates: Vec<EntityId>,
    pub starve_ids: Vec<EntityId>,
    pub ended_use: Vec<EntityId>,
    pub completed_use: Vec<(EntityId, usize, Vec<u8>)>,
    pub used_items: Vec<(EntityId, ItemStack)>,
    pub expired_item_cooldowns: Vec<(EntityId, String)>,
    pub potion_uses: Vec<(EntityId, Option<String>)>,
    pub periodic_effects: Vec<(EntityId, String, i32)>,
    pub elytra_damage_ids: Vec<EntityId>,
    pub sleeping_ids: Vec<EntityId>,
    pub overworld_players: usize,
    pub overworld_sleeping_ready: usize,
    pub players: usize,
}

/// `difficulty` is the vanilla difficulty ID and `tick` the level tick, both needed by
/// `FoodData.tick` (peaceful drops, starvation thresholds) and `ServerPlayer.tickRegeneration`.
pub(in crate::server::level) fn advance(
    entities: &mut EntityStore,
    difficulty: u8,
    tick: u64,
) -> SurvivalEffects {
    let mut out = SurvivalEffects::default();
    for (ident, tf, living, player, using) in entities.query_mut::<(
        &EntityIdentity,
        &Transform,
        &mut LivingStats,
        &mut PlayerState,
        Option<&mut crate::entity::UsingItem>,
    )>() {
        let id = ident.id;
        out.players += 1;
        let is_overworld = ident.dimension == crate::world::DIM_OVERWORLD;
        let on_ground = tf.on_ground;
        player.ticks_since_last_attack = player.ticks_since_last_attack.saturating_add(1);
        if !living.dead && player.sleeping_pos.is_none() {
            player.time_since_rest = player.time_since_rest.saturating_add(1);
        }
        player.post_impulse_grace_ticks = player.post_impulse_grace_ticks.saturating_sub(1);
        player.shield_cooldown_ticks = player.shield_cooldown_ticks.saturating_sub(1);
        let mut expired_groups = Vec::new();
        for (group, remaining) in &mut player.item_cooldowns {
            *remaining = remaining.saturating_sub(1);
            if *remaining == 0 {
                expired_groups.push(group.clone());
            }
        }
        player
            .item_cooldowns
            .retain(|(_, remaining)| *remaining > 0);
        for group in expired_groups {
            out.expired_item_cooldowns.push((id, group));
        }

        // Sleep progression
        if is_overworld {
            out.overworld_players += 1;
            if player.sleeping_pos.is_some() {
                player.sleep_ticks = player.sleep_ticks.saturating_add(1);
                out.sleeping_ids.push(id);
                if player.sleep_ticks >= 100 {
                    out.overworld_sleeping_ready += 1;
                }
            }
        }

        // Elytra gliding physics & durability tick
        if player.fall_flying {
            if !player.can_glide(on_ground) {
                player.fall_flying = false;
                player.fall_flying_ticks = 0;
                out.pose_updates.push(id);
            } else {
                player.fall_flying_ticks = player.fall_flying_ticks.saturating_add(1);
                if player.fall_flying_ticks.is_multiple_of(20)
                    && matches!(player.game_mode, GameMode::Survival | GameMode::Adventure)
                {
                    out.elytra_damage_ids.push(id);
                }
                living.fall_distance = 0.0;
            }
        }

        // Status effect duration countdown.
        let mut retained: Vec<ActiveEffect> = Vec::with_capacity(player.effects.len());
        for mut effect in player.effects.drain(..) {
            if effect.tick() {
                if effect.duration > 0
                    && let Some(name) =
                        crate::core::GameplayTables::global().mob_effect_name(effect.effect_id)
                {
                    // HungerMobEffect overrides shouldApplyEffectTickThisTick to every tick.
                    let every_tick = name == "minecraft:hunger";
                    let base = if name == "minecraft:poison" { 25 } else { 50 };
                    let interval = (base >> effect.amplifier.clamp(0, 6)).max(1);
                    if every_tick || effect.duration % interval == 0 {
                        out.periodic_effects
                            .push((id, name.to_owned(), effect.amplifier));
                    }
                }
                retained.push(effect);
            } else {
                out.expired_effects.push((id, effect.effect_id));
            }
        }
        player.effects = retained;

        // Active item use (eating/bow/shield).
        if let Some(using) = using {
            use super::item_use::{self, UseStep};
            match item_use::advance(using, living, player) {
                UseStep::Continue => (),
                UseStep::Interrupt => out.ended_use.push(id),
                UseStep::Finish { props, name } => {
                    out.ended_use.push(id);
                    let stack = player.inventory.get(using.slot).clone();
                    if name == "minecraft:milk_bucket" {
                        let cleared: Vec<u32> =
                            player.effects.drain(..).map(|ef| ef.effect_id).collect();
                        for eid in cleared {
                            out.expired_effects.push((id, eid));
                        }
                        if matches!(player.game_mode, GameMode::Survival | GameMode::Adventure)
                            && let Some(bucket) = ItemStack::from_name("minecraft:bucket", 1)
                        {
                            player.inventory.set(using.slot, bucket.clone());
                            let state_id = player.inventory.next_state_id();
                            let slot_pkt = crate::protocol::packets::encode_container_set_slot(
                                0,
                                state_id,
                                using.slot as i16,
                                &bucket,
                            );
                            out.completed_use.push((id, using.slot, slot_pkt));
                        }
                        continue;
                    }
                    if props.nutrition > 0 {
                        hunger::eat_food(living, props.nutrition, props.saturation);
                    }
                    let consumes_item =
                        matches!(player.game_mode, GameMode::Survival | GameMode::Adventure);
                    let mut new_stack = stack.clone();
                    if consumes_item {
                        new_stack.split(1);
                        if name == "minecraft:potion"
                            && let Some(bottle) = ItemStack::from_name("minecraft:glass_bottle", 1)
                        {
                            if new_stack.is_empty() {
                                new_stack = bottle;
                            } else {
                                let _ = player.inventory.add_item(bottle);
                            }
                        }
                        player.inventory.set(using.slot, new_stack.clone());
                    }
                    let state_id = player.inventory.next_state_id();
                    let slot_pkt = crate::protocol::packets::encode_container_set_slot(
                        0,
                        state_id,
                        using.slot as i16,
                        &new_stack,
                    );
                    out.completed_use.push((id, using.slot, slot_pkt));
                    out.used_items.push((id, stack.clone()));
                    let health_pkt = crate::protocol::packets::encode_set_health(
                        living.health,
                        living.food,
                        living.saturation,
                    );
                    out.health_packets.push((id, health_pkt));
                    // Potion effect application hook.
                    if name.contains("potion") {
                        out.potion_uses
                            .push((id, stack.components().potion_id.clone()));
                    }
                }
            }
        }

        // FoodData.tick: one exhaustion drop, then regen or starvation.
        let mut health_changed = hunger::tick_exhaustion(living, difficulty);
        if difficulty == hunger::DIFFICULTY_PEACEFUL
            && tick.is_multiple_of(20)
            && hunger::tick_peaceful_regen(living)
        {
            health_changed = true;
        }
        if hunger::tick_regen(living, &mut player.regen_timer) {
            health_changed = true;
        }
        if hunger::tick_starvation(living, &mut player.starve_timer, difficulty) {
            out.starve_ids.push(id);
        }
        if living.food <= hunger::SPRINT_LEVEL && player.sprinting {
            player.sprinting = false;
            out.pose_updates.push(id);
        }
        if health_changed {
            out.health_packets.push((
                id,
                crate::protocol::packets::encode_set_health(
                    living.health,
                    living.food,
                    living.saturation,
                ),
            ));
        }
    }

    out
}
