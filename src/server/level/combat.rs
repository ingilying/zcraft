//! Combat, unified damage (`hurt`), knockback, death, and respawn handlers for `ServerLevel`.

use crate::api::{DamageKind, EntityDamageEvent, PlayerDeathEvent, PlayerRespawnEvent};
use crate::core::{GameRegistries, Identifier, Vec3};
use crate::entity::ai::TargetGoal;
use crate::entity::components::{Retaliation, SulfurCubeState};
use crate::entity::{
    Ageable, Collider, EntityId, EntityIdentity, GameMode, ItemStack, LivingStats, MobCombatTarget,
    MobCore, MobKind, MobNavigation, PlayerState, ProjectileData, Transform, Velocity,
    VillagerState, knockback_motion,
};
use crate::protocol::entity_data::{
    DATA_AGEABLE_BABY, DATA_ZOMBIE_VILLAGER_DATA, EntityDataValue, encode_set_entity_data,
};
use crate::protocol::packets::{
    ClientboundRespawnPacket, encode_player_combat_kill, encode_set_entity_motion,
    encode_set_health, ids, obfuscate_seed,
};
use crate::world::noise::coord_hash;

use super::{OutboundPacket, ServerLevel};

/// Runtime-only living combat references. UUIDs prevent recycled entity IDs
/// from turning a later spawn into a wolf's target.
#[derive(Clone, Copy, Default)]
pub(super) struct CombatHistory {
    pub attacked_by: Option<(uuid::Uuid, u64)>,
    pub attacked: Option<(uuid::Uuid, u64)>,
}

#[derive(PartialEq, Eq)]
pub(super) enum DamageOutcome {
    Applied,
    Ignored,
    Cancelled,
}

fn zombie_infection_chance(difficulty: u8) -> u8 {
    match difficulty {
        2 => 50,
        3 => 100,
        _ => 0,
    }
}

impl ServerLevel {
    /// Applies durability loss to the player's currently selected weapon/item (`amount` points),
    /// honoring `minecraft:unbreaking` and `unbreakable`.
    pub(super) fn damage_held_weapon(&mut self, entity_id: EntityId, amount: u32) {
        self.damage_inventory_slot(entity_id, None, amount);
    }

    pub(super) fn damage_inventory_slot(
        &mut self,
        entity_id: EntityId,
        explicit_slot: Option<usize>,
        amount: u32,
    ) {
        if amount == 0 {
            return;
        }
        let tables = crate::core::GameplayTables::global();
        let (slot_idx, updated, broken, pos, state_id) = {
            let Some((tf, player)) = self
                .entities
                .query_one_mut::<(&Transform, &mut PlayerState)>(entity_id)
            else {
                return;
            };
            let pos = tf.position;
            let idx = explicit_slot.unwrap_or_else(|| player.inventory.selected_slot_index());
            let mut stack = player.inventory.get(idx).clone();
            if stack.is_empty() || stack.components().unbreakable {
                return;
            }
            let max_damage = stack
                .components()
                .max_damage
                .map(|d| d.max(0) as u32)
                .unwrap_or_else(|| u32::from(tables.item_max_damage(stack.item_id)));
            if max_damage == 0 {
                return;
            }
            if let Some(unbreaking) =
                crate::entity::mining::enchantment_level(&stack, "minecraft:unbreaking")
                && unbreaking > 0
            {
                let roll = coord_hash(
                    self.current_tick as i64,
                    entity_id,
                    idx as i32,
                    max_damage as i32,
                );
                if !roll.is_multiple_of(u64::from(unbreaking) + 1) {
                    return;
                }
            }
            let new_damage = (stack.components().damage.unwrap_or(0).max(0) as u32) + amount;
            let broken = new_damage >= max_damage;
            if broken {
                stack = ItemStack::empty();
            } else {
                stack.components_mut().damage = Some(new_damage as i32);
            }
            player.inventory.set(idx, stack.clone());
            let state_id = player.inventory.next_state_id();
            (idx, stack, broken, pos, state_id)
        };
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_CONTAINER_SET_SLOT,
                crate::protocol::packets::encode_container_set_slot(
                    0,
                    state_id,
                    slot_idx as i16,
                    &updated,
                ),
            ),
        );
        if broken && let Some(sound_id) = tables.sound_event_id("minecraft:entity.item.break") {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SOUND,
                    crate::protocol::packets::encode_sound(sound_id, 0, pos, 1.0, 1.0, 0),
                ),
            );
        }
        self.broadcast_player_equipment(entity_id);
    }

    pub(super) async fn handle_player_attack(
        &mut self,
        attacker_id: EntityId,
        target_id: EntityId,
    ) {
        if attacker_id == target_id {
            return;
        }
        let Some((attacker_dim, attacker_pos)) = self
            .entities
            .query_one::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>(attacker_id)
            .get()
            .ok()
            .filter(|(_, _, living, player)| {
                !living.dead && player.game_mode != GameMode::Spectator
            })
            .map(|(ident, tf, _, _)| (ident.dimension.clone(), tf.position))
        else {
            return;
        };

        let tables = crate::core::GameplayTables::global();
        let (attack_ticks, main_hand) = self
            .with_player(attacker_id, |p| {
                (p.ticks_since_last_attack, p.inventory.held_item().clone())
            })
            .unwrap_or((0, ItemStack::empty()));
        let main_props = tables.item_props(if main_hand.is_empty() {
            0
        } else {
            main_hand.item_id
        });
        let required_strength = tables.item_minimum_attack_charge(if main_hand.is_empty() {
            0
        } else {
            main_hand.item_id
        });
        if required_strength > 0.0 {
            let delay = 20.0 / main_props.attack_speed.max(0.1);
            let optimistic_strength = (attack_ticks as f32 + 5.0) / delay;
            if optimistic_strength < required_strength {
                return;
            }
        }

        // End Dragon fight targets (End Crystals + Ender Dragon) live in `self.dragon_fight`.
        if self.dragon_fight.active && attacker_dim == crate::world::DIM_THE_END {
            if let Some(cpos) = self
                .dragon_fight
                .crystals
                .iter()
                .find(|c| c.alive && c.entity_id == target_id)
                .map(|c| c.pos)
            {
                if attacker_pos.distance_squared(cpos) <= 49.0 {
                    self.destroy_end_crystal(target_id).await;
                }
                return;
            }
            if self
                .dragon_fight
                .dragon_entity_id
                .is_some_and(|id| (id..=id + 8).contains(&target_id))
            {
                if attacker_pos.distance_squared(self.dragon_fight.pos) <= 225.0 {
                    let tables = crate::core::GameplayTables::global();
                    let damage = if let Some((tf, living, player)) =
                        self.entities
                            .query_one_mut::<(&Transform, Option<&LivingStats>, &mut PlayerState)>(
                                attacker_id,
                            ) {
                        let held = player.inventory.held_item().clone();
                        let props =
                            tables.item_props(if held.is_empty() { 0 } else { held.item_id });
                        let ticks = player.ticks_since_last_attack;
                        player.ticks_since_last_attack = 0;
                        let on_ground = tf.on_ground;
                        let fall_distance = living.map(|l| l.fall_distance).unwrap_or(0.0);
                        let is_crit = !on_ground && fall_distance > 0.0;
                        let strength_amp =
                            crate::entity::effect_amplifier(&player.effects, "minecraft:strength");
                        let weakness_amp =
                            crate::entity::effect_amplifier(&player.effects, "minecraft:weakness");
                        let base_damage = (props.attack_damage
                            + strength_amp.map_or(0.0, |a| 3.0 * (a + 1) as f32)
                            - weakness_amp.map_or(0.0, |a| 4.0 * (a + 1) as f32))
                        .max(0.0);
                        let strength =
                            crate::entity::combat::attack_strength(ticks, props.attack_speed);
                        let (mut dmg, _) = crate::entity::combat::compute_melee_damage(
                            base_damage,
                            ticks,
                            props.attack_speed,
                            is_crit,
                            player.sprinting,
                        );
                        dmg += crate::entity::combat::sharpness_bonus(&held, strength);
                        dmg
                    } else {
                        1.0
                    };
                    self.damage_ender_dragon(Some(attacker_id), damage, false)
                        .await;
                }
                return;
            }
        }

        let Some((target_dim, target_pos)) = self
            .entities
            .query_one::<(&EntityIdentity, &Transform)>(target_id)
            .get()
            .ok()
            .map(|(ident, tf)| (ident.dimension.clone(), tf.position))
        else {
            return;
        };
        if attacker_dim != target_dim || attacker_pos.distance_squared(target_pos) > 36.0 {
            return;
        }
        // Deflect Ghast large fireball when struck by a player.
        if self
            .with_projectile(target_id, |p| {
                p.kind == crate::entity::ProjectileKind::LargeFireball
            })
            .unwrap_or(false)
        {
            let (yaw, pitch) = self
                .entities
                .transform(attacker_id)
                .map(|tf| (tf.yaw, tf.pitch))
                .unwrap_or((0.0, 0.0));
            let deflected = crate::entity::launch_velocity(yaw, pitch, 1.5);
            if let Some((tf, vel, proj)) =
                self.entities
                    .query_one_mut::<(&mut Transform, &mut Velocity, &mut ProjectileData)>(
                        target_id,
                    )
            {
                vel.0 = deflected;
                tf.dirty = true;
                proj.shooter_id = Some(attacker_id);
            }
            return;
        }
        let tables = crate::core::GameplayTables::global();
        let Some((tf, living, player)) =
            self.entities
                .query_one_mut::<(&Transform, Option<&mut LivingStats>, &mut PlayerState)>(
                    attacker_id,
                )
        else {
            return;
        };
        let on_ground = tf.on_ground;
        let fall_distance = living.as_deref().map(|l| l.fall_distance).unwrap_or(0.0);
        let held = player.inventory.held_item().clone();
        let props = tables.item_props(if held.is_empty() { 0 } else { held.item_id });
        let ticks = player.ticks_since_last_attack;
        player.ticks_since_last_attack = 0;
        let strength_amp = crate::entity::effect_amplifier(&player.effects, "minecraft:strength");
        let weakness_amp = crate::entity::effect_amplifier(&player.effects, "minecraft:weakness");
        let base_damage = (props.attack_damage
            + strength_amp.map_or(0.0, |a| 3.0 * (a + 1) as f32)
            - weakness_amp.map_or(0.0, |a| 4.0 * (a + 1) as f32))
        .max(0.0);
        let strength = crate::entity::combat::attack_strength(ticks, props.attack_speed);
        let (mut damage, crit) = crate::entity::combat::compute_melee_damage(
            base_damage,
            ticks,
            props.attack_speed,
            !on_ground && fall_distance > 0.0,
            player.sprinting,
        );
        damage += crate::entity::combat::sharpness_bonus(&held, strength);
        let attacker_survival = player.game_mode == GameMode::Survival;
        let held_name = if held.is_empty() {
            String::new()
        } else {
            crate::core::GameRegistries::global()
                .items
                .get_key_by_id(held.item_id)
                .map(ToString::to_string)
                .unwrap_or_default()
        };
        let smash = held_name == "minecraft:mace" && fall_distance > 1.5 && !player.fall_flying;
        let attacker_exhausts =
            matches!(player.game_mode, GameMode::Survival | GameMode::Adventure);
        if crit {
            let _ = strength;
            self.broadcast_to_observers(
                &attacker_dim,
                attacker_id,
                true,
                OutboundPacket::new(
                    ids::PLAY_CB_ANIMATE,
                    crate::protocol::packets::encode_animate(attacker_id, 1),
                ),
            );
        }
        // Sweeping edge: a charged sword strikes nearby entities too.
        let sweep = held_name.ends_with("_sword") && strength > 0.9;
        let player_sprinting = self
            .entities
            .player(attacker_id)
            .is_some_and(|p| p.sprinting);
        let did_hurt = self.hurt(target_id, Some(attacker_id), DamageKind::Melee, damage);
        // `Player.attack` charges combat exhaustion only when the strike landed.
        if did_hurt
            && attacker_exhausts
            && let Some(living) = self.entities.living_mut(attacker_id)
        {
            crate::entity::hunger::add_exhaustion(living, crate::entity::hunger::EXHAUSTION_ATTACK);
        }
        // Player.attack: hurt applies the default 0.4 knockback; then
        // causeExtraKnockback applies getKnockback (Knockback enchantment / 2)
        // plus 0.5 for a full-strength sprint hit along the attacker's facing.
        let knockback_enchant =
            crate::entity::mining::enchantment_level(&held, "minecraft:knockback").unwrap_or(0);
        let knockback_attack = player_sprinting && strength > 0.9;
        let extra_knockback =
            f64::from(knockback_enchant) * 0.5 + if knockback_attack { 0.5 } else { 0.0 };
        if did_hurt && extra_knockback > 0.0 {
            let yaw = self
                .entities
                .transform(attacker_id)
                .map(|tf| tf.yaw)
                .unwrap_or(0.0);
            let yaw = f64::from(yaw).to_radians();
            let away = Vec3::new(-yaw.sin(), 0.0, yaw.cos());
            self.apply_knockback_to(target_id, away, extra_knockback);
            if let Some(vel) = self.entities.query_one_mut::<&mut Velocity>(attacker_id) {
                vel.0.x *= 0.6;
                vel.0.z *= 0.6;
            }
            self.set_player_sprinting(attacker_id, false);
        }
        // MaceItem.hurtEnemy and postHurtEnemy run only on a successful strike.
        if did_hurt
            && smash
            && let Some((player, living, velocity)) =
                self.entities
                    .query_one_mut::<(&mut PlayerState, &mut LivingStats, &mut Velocity)>(
                        attacker_id,
                    )
        {
            player.post_impulse_grace_ticks = player.post_impulse_grace_ticks.max(40);
            living.fall_distance = 0.;
            velocity.0.y = f64::from(0.01_f32);
            let motion = encode_set_entity_motion(attacker_id, velocity.0);
            self.send_to(
                attacker_id,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_MOTION, motion),
            );
        }
        if did_hurt && attacker_survival && !held.is_empty() {
            self.damage_held_weapon(attacker_id, 1);
        }
        if sweep {
            let nearby: Vec<EntityId> = self
                .entities
                .query::<hecs::With<(&EntityIdentity, &Transform), &LivingStats>>()
                .iter()
                .filter(|(ident, tf)| {
                    ident.id != attacker_id
                        && ident.id != target_id
                        && ident.dimension == attacker_dim
                        && tf.position.distance_squared(target_pos) <= 9.0
                })
                .map(|(ident, _)| ident.id)
                .collect();
            for id in nearby {
                if self.hurt(id, Some(attacker_id), DamageKind::Melee, damage * 0.4) {
                    // Player.doSweepAttack applies an additional 0.4 knockback in
                    // the attacker's facing direction after hurt's default knockback.
                    let yaw = self
                        .entities
                        .transform(attacker_id)
                        .map(|tf| tf.yaw)
                        .unwrap_or(0.0);
                    let yaw = f64::from(yaw).to_radians();
                    let away = Vec3::new(-yaw.sin(), 0.0, yaw.cos());
                    self.apply_knockback_to(id, away, 0.4);
                }
            }
        }
    }

    /// Applies Paper `LivingEntity.knockback` velocity (including the victim's
    /// Knockback Resistance attribute) and broadcasts the entity motion packet.
    /// Paper `SulfurCube.primeTime`: starts the fuse and plays the TNT primed cue.
    pub(crate) fn prime_sulfur_cube(&mut self, id: EntityId, imminent: bool) -> bool {
        let Some((dim, pos, explosion)) = self
            .entities
            .query_one::<(&EntityIdentity, &Transform, &SulfurCubeState, &LivingStats)>(id)
            .get()
            .ok()
            .and_then(|(ident, tf, sulfur, living)| {
                (!living.dead && living.health > 0.0 && !sulfur.is_primed()).then_some((
                    ident.dimension.clone(),
                    tf.position,
                    sulfur.explosion,
                ))
            })
        else {
            return false;
        };
        let Some((_power, _fire, base_fuse)) = explosion else {
            return false;
        };
        if !self.level_data.tnt_explodes {
            return false;
        }
        let fuse_time = if imminent {
            let mut rng = crate::world::noise::LegacyRandomSource::new(
                self.level_data.seed ^ self.current_tick as i64 ^ i64::from(id),
            );
            let span = (base_fuse / 4).max(1) as u32;
            base_fuse / 8 + rng.next_u32_bounded(span) as i32
        } else {
            base_fuse
        };
        if let Some(mut sulfur) = self.entities.get_comp_mut::<SulfurCubeState>(id) {
            sulfur.fuse = fuse_time;
            sulfur.max_fuse = fuse_time;
        }
        if let Some(sound) =
            crate::core::GameplayTables::global().sound_event_id("minecraft:entity.tnt.primed")
        {
            let body = crate::protocol::packets::encode_sound(
                sound,
                0,
                pos,
                1.0,
                1.0,
                self.current_tick as i64,
            );
            self.broadcast_within_range_in_dimension(
                &dim,
                pos,
                -1,
                16.0 * 16.0,
                OutboundPacket::new(ids::PLAY_CB_SOUND, body),
            );
        }
        true
    }

    pub(super) fn apply_knockback_to(&mut self, victim_id: EntityId, away: Vec3, power: f64) {
        let resistance = self
            .entities
            .query_one::<&MobCore>(victim_id)
            .get()
            .ok()
            .map(|mob| f64::from(mob.mob_kind.knockback_resistance().clamp(0.0, 1.0)))
            .unwrap_or(0.0);
        let power = power * (1.0 - resistance);
        let (Some(on_ground), Some(old_vel)) = (
            self.entities.transform(victim_id).map(|tf| tf.on_ground),
            self.entities.velocity(victim_id),
        ) else {
            return;
        };
        let kb = knockback_motion(old_vel, on_ground, away, power);
        self.entities.set_velocity(victim_id, kb);
        let dim = self.entity_dimension(victim_id).to_owned();
        self.broadcast_to_observers(
            &dim,
            victim_id,
            true,
            OutboundPacket::new(
                ids::PLAY_CB_SET_ENTITY_MOTION,
                encode_set_entity_motion(victim_id, kb),
            ),
        );
    }

    /// Unified damage entry point (`ServerLevel.hurt`): checks invulnerability/game mode,
    /// dispatches `EntityDamageEvent`, applies health & knockback, and triggers death when `<= 0`.
    pub fn hurt(
        &mut self,
        victim_id: EntityId,
        attacker_id: Option<EntityId>,
        kind: DamageKind,
        amount: f32,
    ) -> bool {
        self.hurt_outcome(victim_id, attacker_id, kind, amount) == DamageOutcome::Applied
    }

    /// Hurt variant used by projectiles: default knockback pushes along the
    /// projectile's horizontal travel direction instead of away from the shooter.
    pub(super) fn hurt_with_knockback_direction(
        &mut self,
        victim_id: EntityId,
        attacker_id: Option<EntityId>,
        kind: DamageKind,
        amount: f32,
        direction: Vec3,
        projectile: EntityId,
    ) -> bool {
        self.hurt_outcome_with_direction(
            victim_id,
            attacker_id,
            kind,
            amount,
            Some((direction, projectile)),
        ) == DamageOutcome::Applied
    }

    pub(super) fn hurt_outcome(
        &mut self,
        victim_id: EntityId,
        attacker_id: Option<EntityId>,
        kind: DamageKind,
        amount: f32,
    ) -> DamageOutcome {
        self.hurt_outcome_with_direction(victim_id, attacker_id, kind, amount, None)
    }

    fn hurt_outcome_with_direction(
        &mut self,
        victim_id: EntityId,
        attacker_id: Option<EntityId>,
        kind: DamageKind,
        amount: f32,
        projectile: Option<(Vec3, EntityId)>,
    ) -> DamageOutcome {
        let amount = if self.armadillo_curled(victim_id) {
            ((amount - 1.) / 2.).max(0.)
        } else {
            amount
        };
        let spikes = self
            .entities
            .get_comp_mut::<crate::entity::GuardianState>(victim_id)
            .is_some_and(|mut g| {
                g.force_stroll = true;
                !g.moving
            });
        if spikes
            && kind == DamageKind::Melee
            && let Some(source) = attacker_id
            && source != victim_id
            && self.entity_health(source).is_some()
        {
            self.hurt(source, Some(victim_id), DamageKind::Magic, 2.);
        }
        let (can_hurt, victim_pos) = {
            let mut q = self.entities.query_one::<(
                &Transform,
                &LivingStats,
                Option<&PlayerState>,
                Option<&MobCore>,
            )>(victim_id);
            match q.get() {
                Ok((tf, living, player, mob)) => {
                    let is_invuln_mode = player.is_some_and(|p| match kind {
                        DamageKind::OutOfWorld => p.game_mode == GameMode::Spectator,
                        _ => matches!(p.game_mode, GameMode::Creative | GameMode::Spectator),
                    });
                    let fire_immune = matches!(
                        kind,
                        DamageKind::Lava
                            | DamageKind::InFire
                            | DamageKind::OnFire
                            | DamageKind::HotFloor
                    ) && (self
                        .has_effect(victim_id, "minecraft:fire_resistance")
                        || mob.is_some_and(|m| m.mob_kind.is_fire_immune()));
                    let fall_immune = kind == DamageKind::Fall
                        && mob.is_some_and(|m| m.mob_kind.is_fall_damage_immune());
                    let living_ok = !living.dead && living.invulnerable_ticks == 0;
                    (
                        !is_invuln_mode && !fire_immune && !fall_immune && living_ok,
                        tf.position,
                    )
                }
                Err(_) => return DamageOutcome::Ignored,
            }
        };

        if self.mob_kind(victim_id) == Some(crate::entity::ai::ALLAY)
            && let Some(uuid) = attacker_id.and_then(|a| self.entity_uuid(a))
            && self.mob_brain_memory(victim_id, crate::entity::MemoryModuleType::LikedPlayer)
                == Some(crate::entity::MemoryValue::Uuid(uuid))
        {
            return DamageOutcome::Ignored;
        }
        if !can_hurt || amount <= 0.0 {
            return DamageOutcome::Ignored;
        }
        let mut amount = amount;
        if self.mob_kind(victim_id) == Some(MobKind::Bat) {
            self.set_bat_resting(victim_id, false, None);
        }
        if self.mob_kind(victim_id) == Some(MobKind::Witch) {
            if attacker_id == Some(victim_id) {
                return DamageOutcome::Ignored;
            }
            if matches!(kind, DamageKind::Magic) {
                amount *= 0.15;
            }
            if let Some(mut witch) = self
                .entities
                .get_comp_mut::<crate::entity::components::WitchState>(victim_id)
            {
                witch.last_fire_damage_tick = matches!(
                    kind,
                    DamageKind::Lava
                        | DamageKind::InFire
                        | DamageKind::OnFire
                        | DamageKind::HotFloor
                )
                .then_some(self.current_tick);
            }
        }

        // Paper `Enderman.hurtServer`: immune to projectiles when not riding a vehicle;
        // repeatedly attempts to teleport away (up to 64 attempts).
        if self.mob_kind(victim_id) == Some(MobKind::Enderman)
            && matches!(
                kind,
                DamageKind::Arrow | DamageKind::Trident | DamageKind::WindCharge
            )
            && !self
                .entities
                .get_comp::<crate::entity::MobMount>(victim_id)
                .is_some_and(|m| m.vehicle_id.is_some())
        {
            self.enderman_repeatedly_teleport(victim_id);
            return DamageOutcome::Ignored;
        }

        let mut ev = EntityDamageEvent {
            victim_id,
            attacker_id,
            kind,
            amount,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);
        if ev.cancelled {
            return DamageOutcome::Cancelled;
        }
        if ev.amount <= 0.0 {
            return DamageOutcome::Ignored;
        }
        let projectile_burning = projectile.is_some_and(|(_, pid)| {
            self.entities
                .get_comp::<crate::entity::ProjectileData>(pid)
                .is_some_and(|p| p.arrow.burning)
        });
        if self
            .mob_kind(victim_id)
            .is_some_and(crate::entity::ai::MobKind::is_sulfur_cube)
            && let Some(sulfur) = self
                .entities
                .get_comp::<SulfurCubeState>(victim_id)
                .map(|s| (*s).clone())
        {
            if sulfur.is_primed() {
                return DamageOutcome::Ignored;
            }
            if sulfur.has_body_item() {
                let fire_source = matches!(
                    kind,
                    DamageKind::Lava
                        | DamageKind::InFire
                        | DamageKind::OnFire
                        | DamageKind::HotFloor
                ) || (kind == DamageKind::Arrow && projectile_burning);
                if sulfur.can_explode() {
                    if kind == DamageKind::Explosion {
                        self.prime_sulfur_cube(victim_id, true);
                    } else if fire_source {
                        self.prime_sulfur_cube(victim_id, false);
                    }
                }
                let immune = matches!(
                    kind,
                    DamageKind::Arrow
                        | DamageKind::Cactus
                        | DamageKind::Fall
                        | DamageKind::Freeze
                        | DamageKind::HotFloor
                        | DamageKind::Melee
                        | DamageKind::Explosion
                        | DamageKind::SweetBerryBush
                        | DamageKind::Trident
                        | DamageKind::WindCharge
                );
                if immune {
                    if !matches!(
                        kind,
                        DamageKind::Arrow
                            | DamageKind::Cactus
                            | DamageKind::Fall
                            | DamageKind::Freeze
                            | DamageKind::HotFloor
                            | DamageKind::Explosion
                            | DamageKind::SweetBerryBush
                            | DamageKind::WindCharge
                    ) && let Some(away) = attacker_id
                        .and_then(|aid| self.entities.position(aid))
                        .map(|p| Vec3::new(victim_pos.x - p.x, 0., victim_pos.z - p.z))
                    {
                        self.apply_knockback_to(victim_id, away, 0.4);
                    }
                    return DamageOutcome::Ignored;
                }
            }
        }
        let mut ev_amount = ev.amount;
        let knockback_direction = projectile.map(|(direction, _)| direction);
        let piercing = kind == DamageKind::Arrow
            && projectile.is_some_and(|(_, id)| {
                self.entities
                    .get_comp::<crate::entity::ProjectileData>(id)
                    .is_some_and(|p| p.arrow.piercing > 0)
            });
        // A shield faces the incoming projectile, even if the shooter has moved.
        if matches!(
            kind,
            DamageKind::Melee | DamageKind::Arrow | DamageKind::Trident | DamageKind::WindCharge
        ) && !piercing
            && let Some(attacker_pos) = knockback_direction
                .map(|d| Vec3::new(victim_pos.x - d.x, victim_pos.y, victim_pos.z - d.z))
                .or_else(|| attacker_id.and_then(|aid| self.entities.position(aid)))
        {
            let victim_yaw = self
                .entities
                .transform(victim_id)
                .map(|tf| tf.yaw)
                .unwrap_or(0.0);
            if let Some(shield_use) = self.item_use(victim_id).filter(|u| {
                crate::core::GameRegistries::global()
                    .items
                    .get_key_by_id(u.item_id)
                    .is_some_and(|k| k.to_string() == "minecraft:shield")
            }) && crate::entity::combat::shield_blocks_attack(
                victim_yaw,
                (victim_pos.x, victim_pos.y, victim_pos.z),
                (attacker_pos.x, attacker_pos.y, attacker_pos.z),
            ) {
                let attacker_axe = kind == DamageKind::Melee
                    && attacker_id
                        .and_then(|aid| self.with_player(aid, |p| p.inventory.held_item().clone()))
                        .is_some_and(|stack| {
                            !stack.is_empty()
                                && crate::core::GameRegistries::global()
                                    .items
                                    .get_key_by_id(stack.item_id)
                                    .is_some_and(|k| k.to_string().ends_with("_axe"))
                        });
                let victim_dim = self.entity_dimension(victim_id).to_owned();
                self.broadcast_to_observers(
                    &victim_dim,
                    victim_id,
                    true,
                    OutboundPacket::new(
                        ids::PLAY_CB_ENTITY_EVENT,
                        crate::protocol::packets::encode_entity_event(victim_id, 29),
                    ),
                );
                if attacker_axe {
                    self.broadcast_to_observers(
                        &victim_dim,
                        victim_id,
                        true,
                        OutboundPacket::new(
                            ids::PLAY_CB_ENTITY_EVENT,
                            crate::protocol::packets::encode_entity_event(victim_id, 30),
                        ),
                    );
                    if let Some(p) = self.entities.player_mut(victim_id) {
                        p.shield_cooldown_ticks = 100;
                    }
                    if let Ok(group) = Identifier::parse("minecraft:shield") {
                        self.send_to(
                            victim_id,
                            OutboundPacket::new(
                                ids::PLAY_CB_COOLDOWN,
                                crate::protocol::packets::encode_cooldown(&group, 100),
                            ),
                        );
                    }
                    self.take_item_use(victim_id);
                } else {
                    // Damage shield durability.
                    if let Some(p) = self.entities.player_mut(victim_id) {
                        let slot = shield_use.slot;
                        let mut shield = p.inventory.get(slot).clone();
                        let max = shield
                            .components()
                            .max_damage
                            .or_else(|| shield.max_damage())
                            .unwrap_or(336);
                        let damage_value = shield.components().damage.unwrap_or(0) + 1;
                        if damage_value >= max {
                            p.inventory.set(slot, ItemStack::empty());
                            self.take_item_use(victim_id);
                        } else {
                            shield.components_mut().damage = Some(damage_value);
                            p.inventory.set(slot, shield);
                        }
                    }
                }
                return DamageOutcome::Ignored;
            }
        }
        match kind {
            DamageKind::Melee
            | DamageKind::Arrow
            | DamageKind::Trident
            | DamageKind::WindCharge
            | DamageKind::Lava
            | DamageKind::InFire
            | DamageKind::Cactus
            | DamageKind::SweetBerryBush
            | DamageKind::HotFloor
            | DamageKind::Explosion
            | DamageKind::LightningBolt => {
                let (armor, toughness, epf, resistance) = if let Some(player) =
                    self.entities.player(victim_id)
                {
                    let slots = player.inventory.slots();
                    let (armor, toughness) = crate::entity::combat::armor_totals(slots);
                    let mut stacks: Vec<&ItemStack> = Vec::new();
                    for i in [5usize, 6, 7, 8] {
                        stacks.push(&slots[i]);
                    }
                    let mut epf = crate::entity::combat::protection_epf_for(&stacks, false);
                    if kind == DamageKind::Explosion {
                        epf = epf.saturating_add(
                            crate::entity::combat::blast_protection(slots).saturating_mul(2),
                        );
                    }
                    let resistance =
                        crate::entity::effect_amplifier(&player.effects, "minecraft:resistance");
                    (armor, toughness, epf, resistance)
                } else {
                    let armor = self
                        .entities
                        .get_comp::<crate::entity::components::CubeSize>(victim_id)
                        .zip(self.mob_kind(victim_id))
                        .map(|(size, kind)| kind.cube_armor(size.0))
                        .unwrap_or(0.0);
                    (armor, 0.0, 0, None)
                };
                let after_armor = crate::entity::combat::apply_armor(ev_amount, armor, toughness);
                let after_ench =
                    crate::entity::combat::apply_enchantment_protection(after_armor, epf);
                ev_amount = crate::entity::combat::apply_resistance(after_ench, resistance);
            }
            DamageKind::Fall => {
                if let Some(player) = self.entities.player(victim_id) {
                    let slots = player.inventory.slots();
                    let stacks = [&slots[5], &slots[6], &slots[7], &slots[8]];
                    let epf = crate::entity::combat::protection_epf_for(&stacks, true);
                    let after_ench =
                        crate::entity::combat::apply_enchantment_protection(ev_amount, epf);
                    let resistance =
                        crate::entity::effect_amplifier(&player.effects, "minecraft:resistance");
                    ev_amount = crate::entity::combat::apply_resistance(after_ench, resistance);
                }
            }
            DamageKind::Generic
            | DamageKind::Starve
            | DamageKind::Cramming
            | DamageKind::DryOut
            | DamageKind::Drown
            | DamageKind::OnFire
            | DamageKind::InWall
            | DamageKind::Freeze
            | DamageKind::FlyIntoWall
            | DamageKind::Magic => {
                if let Some(player) = self.entities.player(victim_id) {
                    let resistance =
                        crate::entity::effect_amplifier(&player.effects, "minecraft:resistance");
                    ev_amount = crate::entity::combat::apply_resistance(ev_amount, resistance);
                }
            }
            DamageKind::OutOfWorld => {}
        }
        if ev_amount <= 0.0 {
            return DamageOutcome::Ignored;
        }

        let damage_type_id = match kind {
            DamageKind::Fall => "minecraft:fall",
            DamageKind::Arrow => "minecraft:arrow",
            DamageKind::Trident => "minecraft:trident",
            DamageKind::WindCharge => "minecraft:wind_charge",
            DamageKind::Melee => {
                let attacker_is_player =
                    attacker_id.is_some_and(|aid| self.entities.player(aid).is_some());
                if attacker_is_player {
                    "minecraft:player_attack"
                } else {
                    "minecraft:mob_attack"
                }
            }
            DamageKind::Generic => "minecraft:generic",
            DamageKind::Starve => "minecraft:starve",
            DamageKind::Cramming => "minecraft:cramming",
            DamageKind::DryOut => "minecraft:dry_out",
            DamageKind::Drown => "minecraft:drown",
            DamageKind::Lava => "minecraft:lava",
            DamageKind::InFire => "minecraft:in_fire",
            DamageKind::OnFire => "minecraft:on_fire",
            DamageKind::OutOfWorld => "minecraft:out_of_world",
            DamageKind::InWall => "minecraft:in_wall",
            DamageKind::Cactus => "minecraft:cactus",
            DamageKind::SweetBerryBush => "minecraft:sweet_berry_bush",
            DamageKind::HotFloor => "minecraft:hot_floor",
            DamageKind::Freeze => "minecraft:freeze",
            DamageKind::FlyIntoWall => "minecraft:fly_into_wall",
            DamageKind::Explosion => "minecraft:explosion",
            DamageKind::LightningBolt => "minecraft:lightning_bolt",
            DamageKind::Magic => "minecraft:magic",
        };
        // `Player.actuallyHurt` adds the damage type's exhaustion for players only.
        let exhaustion = if self.entities.player(victim_id).is_some() {
            self.gameplay_data
                .damage_types
                .get(damage_type_id)
                .map(|d| d.exhaustion)
                .unwrap_or(0.0)
        } else {
            0.0
        };

        let Some(entity_type_id) = self.entities.entity_type_id(victim_id) else {
            return DamageOutcome::Ignored;
        };
        let apply_damage = |living: &mut LivingStats| -> (f32, i32, f32, bool) {
            living.health = (living.health - ev_amount).max(0.0);
            crate::entity::hunger::add_exhaustion(living, exhaustion);
            living.invulnerable_ticks = 10;
            (
                living.health,
                living.food,
                living.saturation,
                living.health <= 0.0,
            )
        };
        // Disjoint mutable `LivingStats` borrow when attacker and victim are distinct entities.
        let Some((mut new_health, food, saturation, mut died)) = (if let Some(aid) =
            attacker_id.filter(|&aid| aid != victim_id)
            && let (Some(ah), Some(vh)) =
                (self.entities.handle(aid), self.entities.handle(victim_id))
        {
            let mut living_view = self.entities.view_mut::<&mut LivingStats>();
            let [_attacker_living, victim_living] = living_view.get_disjoint_mut([ah, vh]);
            victim_living.map(apply_damage)
        } else {
            self.entities.living_mut(victim_id).map(apply_damage)
        }) else {
            return DamageOutcome::Ignored;
        };

        let mut totem_used = false;
        // Totem of Undying check (mainhand or offhand, bypassed only by void damage).
        if died
            && kind != DamageKind::OutOfWorld
            && let Some(player) = self.entities.player_mut(victim_id)
        {
            let main_slot = player.inventory.selected_slot_index();
            let totem_slot = [main_slot, crate::entity::OFFHAND_SLOT]
                .into_iter()
                .find(|&s| {
                    let st = player.inventory.get(s);
                    !st.is_empty()
                        && GameRegistries::global()
                            .items
                            .get_key_by_id(st.item_id)
                            .is_some_and(|k| k.to_string() == "minecraft:totem_of_undying")
                });
            if let Some(tslot) = totem_slot {
                let mut st = player.inventory.get(tslot).clone();
                st.split(1);
                player.inventory.set(tslot, st);
                died = false;
                totem_used = true;
            }
        }
        if let Some(living) = self.entities.living_mut(victim_id) {
            if totem_used {
                living.health = 1.0;
                new_health = 1.0;
            } else if died {
                living.dead = true;
            }
        }
        if died {
            if let Some(player) = self.entities.player_mut(victim_id) {
                player.time_since_rest = 0;
            }
        }
        if died {
            self.cancel_player_actions(victim_id);
        }
        let player_name = self.entities.player(victim_id).map(|p| p.name.clone());

        let victim_dim = self.entity_dimension(victim_id).to_owned();
        if totem_used {
            self.broadcast_to_observers(
                &victim_dim,
                victim_id,
                true,
                OutboundPacket::new(
                    ids::PLAY_CB_ENTITY_EVENT,
                    crate::protocol::packets::encode_entity_event(victim_id, 35),
                ),
            );
            self.apply_effect(victim_id, "minecraft:regeneration", 1, 900);
            self.apply_effect(victim_id, "minecraft:absorption", 1, 100);
            self.apply_effect(victim_id, "minecraft:fire_resistance", 0, 800);
            self.sync_inventory(victim_id);
            self.broadcast_player_equipment(victim_id);
        }

        if player_name.is_some() {
            self.send_to(
                victim_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_HEALTH,
                    encode_set_health(new_health, food, saturation),
                ),
            );
        }

        // Combat feedback: hurt animation, damage event and hurt sound.
        let victim_yaw = self
            .entities
            .transform(victim_id)
            .map(|tf| tf.yaw)
            .unwrap_or(0.0);
        self.broadcast_to_observers(
            &victim_dim,
            victim_id,
            true,
            OutboundPacket::new(
                ids::PLAY_CB_HURT_ANIMATION,
                crate::protocol::packets::encode_hurt_animation(victim_id, victim_yaw),
            ),
        );
        self.broadcast_to_observers(
            &victim_dim,
            victim_id,
            true,
            OutboundPacket::new(
                ids::PLAY_CB_DAMAGE_EVENT,
                crate::protocol::packets::encode_damage_event(
                    victim_id,
                    GameRegistries::global()
                        .synchronized_registries()
                        .iter()
                        .find(|r| r.registry.path() == "damage_type")
                        .and_then(|r| {
                            r.entries.iter().position(|id| {
                                id.path() == damage_type_id.trim_start_matches("minecraft:")
                            })
                        })
                        .unwrap_or(0) as i32,
                    attacker_id,
                    projectile.map(|(_, id)| id).or(attacker_id),
                    Some(victim_pos),
                ),
            ),
        );
        if let Some(sound_id) =
            crate::core::GameplayTables::global().sound_event_id("minecraft:entity.player.hurt")
        {
            self.broadcast_within_range_in_dimension(
                &victim_dim,
                victim_pos,
                -1,
                16.0 * 16.0,
                OutboundPacket::new(
                    ids::PLAY_CB_SOUND,
                    crate::protocol::packets::encode_sound(
                        sound_id,
                        0, // master
                        victim_pos,
                        1.0,
                        0.8,
                        self.current_tick as i64,
                    ),
                ),
            );
        }

        if let Some(attacker) = attacker_id.filter(|&id| id != victim_id)
            && matches!(
                kind,
                DamageKind::Melee | DamageKind::Arrow | DamageKind::Trident
            )
            && self.entities.get_comp::<LivingStats>(attacker).is_some()
            && let (Some(source), Some(target)) =
                (self.entity_uuid(attacker), self.entity_uuid(victim_id))
        {
            for (id, incoming) in [(victim_id, true), (attacker, false)] {
                let mut history = self
                    .entities
                    .get_comp::<CombatHistory>(id)
                    .map(|h| *h)
                    .unwrap_or_default();
                if incoming {
                    history.attacked_by = Some((source, self.current_tick));
                } else {
                    history.attacked = Some((target, self.current_tick));
                }
                self.entities.insert_one(id, history);
            }
        }

        if !died
            && self.mob_kind(victim_id) == Some(crate::entity::ai::SNIFFER)
            && let Some(mut brain) = self
                .entities
                .get_comp_mut::<crate::entity::MobBrain>(victim_id)
        {
            brain.set_memory(
                crate::entity::MemoryModuleType::IsPanicking,
                crate::entity::MemoryValue::Bool(true),
            );
        }
        if !died && self.mob_kind(victim_id) == Some(crate::entity::ai::ARMADILLO) {
            let living = attacker_id.is_some_and(|a| self.entities.living(a).is_some());
            let environmental = crate::world::TagRegistry::global()
                .has_damage_tag("minecraft:panic_environmental_causes", damage_type_id);
            self.armadillo_hurt(victim_id, living, environmental);
        }

        // PanicGoal reads the last applied damage, including environmental
        // sources without an attacker. A later non-trigger replaces that memory.
        if !died
            && let Some((core, age, aquatic)) = self.entities.query_one_mut::<(
                &MobCore,
                Option<&mut Ageable>,
                Option<&mut crate::entity::aquatic::AquaticMob>,
            )>(victim_id)
            && crate::entity::ai::goals_for_mob(core.mob_kind)
                .contains(&crate::entity::ai::MobGoal::Panic)
        {
            let tags = if self.gameplay_data.tags.is_empty() {
                crate::world::TagRegistry::global()
            } else {
                &self.gameplay_data.tags
            };
            let panic_tick = tags
                .has_damage_tag(
                    if matches!(core.mob_kind, MobKind::Wolf | crate::entity::ai::PANDADATA) {
                        "minecraft:panic_environmental_causes"
                    } else {
                        "minecraft:panic_causes"
                    },
                    damage_type_id,
                )
                .then_some(self.current_tick);
            if let Some(age) = age {
                age.panic_damage_tick = panic_tick;
                age.love_ticks = 0;
            } else if let Some(fish) = aquatic {
                fish.panic_damage_tick = panic_tick;
            }
        }

        if !died
            && self.mob_kind(victim_id) == Some(MobKind::Wolf)
            && let Some(tame) = self
                .entities
                .query_one_mut::<&mut crate::entity::Tameable>(victim_id)
        {
            tame.sitting = false;
        }
        if !died
            && self.mob_kind(victim_id) == Some(crate::entity::ai::PANDADATA)
            && let Some(panda) = self
                .entities
                .query_one_mut::<&mut crate::entity::components::PandaState>(victim_id)
        {
            panda.set_flag(crate::entity::components::PANDA_FLAG_SIT, false);
            panda.eat_counter = 0;
        }
        if self.entities.player(victim_id).is_some() {
            self.release_parrots(victim_id);
        }
        if matches!(
            self.mob_kind(victim_id),
            Some(crate::entity::ai::SQUID | MobKind::GlowSquid)
        ) {
            self.squid_ink(victim_id, attacker_id);
        }
        if !died
            && let Some(mut c) = self
                .entities
                .get_comp_mut::<crate::entity::components::CopperState>(victim_id)
            && c.phase != 0
        {
            c.phase = 0;
            drop(c);
            self.marine_sync(victim_id, (17, EntityDataValue::CopperGolemState(0)));
        }
        if !died && self.mob_kind(victim_id).is_some_and(MobKind::is_camel) {
            self.camel_stand_up_instantly(victim_id);
        }
        // Record the hit now. HurtByTargetGoal alerts others only when it starts.
        if !died && attacker_id.is_some() {
            let mob_info = self
                .entities
                .query_one::<(&EntityIdentity, &MobCore)>(victim_id)
                .get()
                .ok()
                .map(|(ident, m)| (m.mob_kind, ident.dimension.clone()));
            if let Some((mob_kind, dim)) = mob_info {
                if mob_kind.is_nautilus()
                    && let Some(attacker) = attacker_id
                    && self.valid_mob_attack(victim_id, attacker)
                    && let Some(uuid) = self.entity_uuid(attacker)
                    && let Some(mut brain) = self
                        .entities
                        .get_comp_mut::<crate::entity::MobBrain>(victim_id)
                {
                    brain.erase_memory(crate::entity::MemoryModuleType::CantReachWalkTargetSince);
                    brain.set_memory_with_expiry(
                        crate::entity::MemoryModuleType::AngryAt,
                        crate::entity::MemoryValue::Uuid(uuid),
                        400,
                    );
                }
                if mob_kind.entity_type_name() == "minecraft:axolotl" && !totem_used {
                    let roll = coord_hash(
                        self.current_tick as i64,
                        victim_id,
                        attacker_id.unwrap_or_default(),
                        17,
                    );
                    let previous = new_health + ev_amount;
                    if roll.is_multiple_of(3)
                        && self.entities.living(victim_id).is_some_and(|l| {
                            (((roll >> 32) % 3) as f32) < ev_amount || previous < l.max_health * 0.5
                        })
                        && self
                            .entities
                            .get_comp::<Collider>(victim_id)
                            .is_some_and(|col| {
                                crate::entity::physics::body_fluid(
                                    col.bounding_box(victim_pos),
                                    |bp| self.get_world_block_sync(&dim, bp),
                                )
                                .water()
                            })
                        && let Some((fish, combat)) =
                            self.entities.query_one_mut::<(
                                &mut crate::entity::aquatic::AquaticMob,
                                &mut MobCombatTarget,
                            )>(victim_id)
                        && fish.play_dead == 0
                    {
                        fish.play_dead = 200;
                        if combat.target_entity.take().is_some() {
                            fish.hunting_cooldown = 2400;
                        }
                        self.sync_play_dead(victim_id, &dim, true);
                        self.apply_effect(victim_id, "minecraft:regeneration", 200, 0);
                    }
                }
                if mob_kind.is_abstract_piglin()
                    && let Some(attacker) = attacker_id
                {
                    self.piglin_was_hurt_by(victim_id, attacker);
                }
                if mob_kind == crate::entity::ai::HOGLIN
                    && let Some(attacker) = attacker_id
                {
                    self.hoglin_was_hurt_by(victim_id, attacker);
                }
                if mob_kind == crate::entity::ai::ZOGLIN
                    && let Some(attacker) = attacker_id
                {
                    self.zoglin_was_hurt_by(victim_id, attacker);
                }
                if matches!(
                    mob_kind,
                    crate::entity::ai::FROG
                        | crate::entity::ai::GOAT
                        | crate::entity::ai::COPPER_GOLEM
                        | crate::entity::ai::CAMEL
                        | crate::entity::ai::CAMEL_HUSK
                        | crate::entity::ai::HAPPY_GHAST
                        | MobKind::Piglin
                        | crate::entity::ai::PIGLIN_BRUTE
                        | crate::entity::ai::HOGLIN
                        | crate::entity::ai::ZOGLIN
                        | crate::entity::ai::ALLAY
                        | crate::entity::ai::SNIFFER
                        | crate::entity::ai::ARMADILLO
                        | crate::entity::ai::TADPOLE
                        | crate::entity::ai::AXOLOTL
                        | crate::entity::ai::NAUTILUS
                        | crate::entity::ai::ZOMBIE_NAUTILUS
                ) && let Some(c) = self
                    .entities
                    .query_one_mut::<&mut MobCombatTarget>(victim_id)
                {
                    c.hurt_by_ticks = 100;
                    c.hurt_by_target = attacker_id;
                }
                if TargetGoal::registrations(mob_kind)
                    .iter()
                    .any(|d| d.goal == TargetGoal::HurtBy)
                    && let Some(aid) = attacker_id.filter(|id| *id != victim_id)
                    && !(mob_kind == crate::entity::ai::DOLPHIN
                        && self.mob_kind(aid).is_some_and(|k| {
                            matches!(
                                k.entity_type_name(),
                                "minecraft:guardian" | "minecraft:elder_guardian"
                            )
                        }))
                    && !(mob_kind == MobKind::Drowned
                        && self.mob_kind(aid) == Some(MobKind::Drowned))
                    && !(mob_kind == MobKind::Illusioner
                        && self.mob_kind(aid).is_some_and(|kind| {
                            matches!(
                                kind.entity_type_name(),
                                "minecraft:evoker"
                                    | "minecraft:illusioner"
                                    | "minecraft:pillager"
                                    | "minecraft:ravager"
                                    | "minecraft:vindicator"
                                    | "minecraft:witch"
                            )
                        }))
                    && self
                        .entities
                        .query_one::<(&EntityIdentity, &LivingStats)>(aid)
                        .get()
                        .ok()
                        .is_some_and(|(a_ident, living)| a_ident.dimension == dim && !living.dead)
                    && let Some((nav, combat)) = self
                        .entities
                        .query_one_mut::<(&mut MobNavigation, &mut MobCombatTarget)>(victim_id)
                {
                    combat.hurt_by_target = Some(aid);
                    combat.hurt_by_ticks = 100;
                    combat.pending_retaliation = Some(Retaliation::Direct);
                    nav.repath_cooldown = 0;
                }
                if mob_kind == MobKind::Villager
                    && let Some(age) = self.entities.query_one_mut::<&mut Ageable>(victim_id)
                {
                    age.panic_ticks = 80;
                }
            }
        }

        // Paper `Silverfish.hurtServer`: wake nearby infested blocks when hurt by an entity or
        // any damage type in `#minecraft:always_triggers_silverfish` (e.g. `minecraft:magic`).
        if !died
            && self.mob_kind(victim_id) == Some(crate::entity::ai::SILVERFISH)
            && (attacker_id.is_some() || {
                let tags = if self.gameplay_data.tags.is_empty() {
                    crate::world::TagRegistry::global()
                } else {
                    &self.gameplay_data.tags
                };
                tags.has_damage_tag("minecraft:always_triggers_silverfish", damage_type_id)
                    || kind == DamageKind::Magic
            })
            && let Some(mut sf) = self
                .entities
                .get_comp_mut::<crate::entity::components::SilverfishState>(victim_id)
            && sf.wake_friends_ticks == 0
        {
            // SilverfishWakeUpFriendsGoal.notifyHurt(): adjustedTickDelay(20) = 10.
            sf.wake_friends_ticks = 10;
        }

        // Paper `Enderman.hurtServer`: non-entity damage (e.g. water/rain Drown, fire, fall)
        // triggers a 90% teleport attempt.
        if !died
            && attacker_id.is_none()
            && self.mob_kind(victim_id) == Some(MobKind::Enderman)
            && !self
                .entities
                .get_comp::<crate::entity::MobMount>(victim_id)
                .is_some_and(|m| m.vehicle_id.is_some())
            && !coord_hash(self.current_tick as i64, victim_id, 0, 79).is_multiple_of(10)
        {
            self.enderman_teleport(victim_id);
        }

        if matches!(
            kind,
            DamageKind::Melee | DamageKind::Arrow | DamageKind::Trident
        ) {
            let away = knockback_direction.or_else(|| {
                attacker_id
                    .and_then(|aid| self.entities.position(aid))
                    .map(|attacker_pos| {
                        Vec3::new(
                            victim_pos.x - attacker_pos.x,
                            0.,
                            victim_pos.z - attacker_pos.z,
                        )
                    })
            });
            if let Some(away) = away {
                self.apply_knockback_to(victim_id, away, 0.4);
            }
        }

        if died {
            if let Some(name) = player_name {
                self.tell_neutral_mobs_player_died(victim_id, &victim_dim, victim_pos);
                let mut death_ev = PlayerDeathEvent {
                    entity_id: victim_id,
                    player_name: name.clone(),
                    killer_id: attacker_id,
                    death_message: Some(format!("{name} died")),
                };
                self.events.dispatch(&mut death_ev);
                let message = death_ev
                    .death_message
                    .clone()
                    .unwrap_or_else(|| format!("{name} died"));
                if let Some(msg) = death_ev.death_message {
                    self.broadcast_system_chat(&msg);
                }
                // Drives the client death screen and its Respawn button.
                if let Ok(body) = encode_player_combat_kill(victim_id, &message) {
                    self.send_to(
                        victim_id,
                        OutboundPacket::new(ids::PLAY_CB_PLAYER_COMBAT_KILL, body),
                    );
                }
            } else {
                let victim_dim = self.entity_dimension(victim_id).to_owned();
                let villager_data = self
                    .entities
                    .query_one::<(&MobCore, &VillagerState, Option<&Ageable>)>(victim_id)
                    .get()
                    .ok()
                    .filter(|(core, _, _)| core.mob_kind == MobKind::Villager)
                    .map(|(core, villager, age)| {
                        (
                            villager.clone(),
                            age.is_some_and(|a| a.is_baby),
                            core.persistence_required,
                        )
                    });
                let infection_chance = zombie_infection_chance(self.level_data.difficulty);
                let infected = villager_data.as_ref().is_some_and(|_| {
                    attacker_id.is_some_and(|aid| {
                        matches!(
                            self.mob_kind(aid),
                            Some(
                                MobKind::Zombie
                                    | MobKind::ZombieVillager
                                    | MobKind::Drowned
                                    | crate::entity::ai::HUSK
                            )
                        )
                    }) && infection_chance > 0
                        && coord_hash(
                            self.current_tick as i64,
                            victim_id,
                            attacker_id.unwrap_or_default(),
                            victim_pos.x as i32,
                        ) % 100
                            < u64::from(infection_chance)
                });
                if let Some(player) = attacker_id
                    && self.entities.player(player).is_some()
                {
                    self.axolotl_support(player, victim_id, &victim_dim);
                }
                let frog_drop = attacker_id.and_then(|id| self.frog_kill_drop(id, victim_id));
                let cube_split = self
                    .mob_kind(victim_id)
                    .filter(|kind| kind.is_cube_mob())
                    .and_then(|kind| {
                        self.entities
                            .get_comp::<crate::entity::components::CubeSize>(victim_id)
                            .map(|size| (kind, size.0))
                    })
                    .filter(|(kind, size)| {
                        *size > 1
                            && !(kind.is_sulfur_cube()
                                && self
                                    .entities
                                    .get_comp::<SulfurCubeState>(victim_id)
                                    .is_some_and(|s| s.is_primed()))
                    });
                if matches!(
                    self.mob_kind(victim_id),
                    Some(crate::entity::ai::ALLAY | crate::entity::ai::COPPER_GOLEM)
                ) {
                    self.drop_helper_items(victim_id, &victim_dim, victim_pos);
                }
                if self.mob_kind(victim_id) == Some(MobKind::Piglin) {
                    self.drop_piglin_inventory(victim_id, &victim_dim, victim_pos);
                }
                if let (Some(killer), Some(vkind)) = (attacker_id, self.mob_kind(victim_id)) {
                    self.piglin_on_kill(killer, vkind, victim_pos);
                }
                let sulfur_body = self
                    .entities
                    .get_comp::<SulfurCubeState>(victim_id)
                    .map(|s| s.body_item.clone())
                    .filter(|stack| !stack.is_empty());
                self.entities.despawn(victim_id);
                self.untrack_and_notify_removed(&victim_dim, &[victim_id]);
                if let Some(stack) = sulfur_body {
                    self.spawn_item_entity_in(&victim_dim, stack, victim_pos, 10);
                }
                if let Some((kind, size)) = cube_split {
                    self.spawn_cube_splits(&victim_dim, kind, size, victim_pos, victim_id);
                }
                if infected
                    && let Some((villager, is_baby, persistence_required)) = villager_data
                    && let Some(converted_id) =
                        self.spawn_mob_in(&victim_dim, MobKind::ZombieVillager, victim_pos)
                {
                    let mut metadata = vec![(
                        DATA_ZOMBIE_VILLAGER_DATA,
                        EntityDataValue::VillagerData {
                            villager_type: villager.villager_type,
                            profession: villager.profession,
                            level: villager.level,
                        },
                    )];
                    if let Some((core, vstate, age, collider)) =
                        self.entities.query_one_mut::<(
                            &mut MobCore,
                            &mut VillagerState,
                            Option<&mut Ageable>,
                            &mut Collider,
                        )>(converted_id)
                    {
                        *vstate = villager;
                        core.persistence_required = persistence_required;
                        if let Some(age) = age {
                            age.is_baby = is_baby;
                            *collider = Collider::for_mob(MobKind::ZombieVillager, is_baby);
                        }
                    }
                    if is_baby {
                        metadata.push((DATA_AGEABLE_BABY, EntityDataValue::Boolean(true)));
                    }
                    if let Ok(encoded) = encode_set_entity_data(converted_id, &metadata) {
                        self.broadcast_to_observers(
                            &victim_dim,
                            converted_id,
                            false,
                            OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, encoded),
                        );
                    }
                    return DamageOutcome::Applied;
                }
                // Roll data-driven vanilla entity death drops (`loot_table/entities/<mob>.json`)
                if let Some(key) = GameRegistries::global()
                    .entity_types
                    .get_key_by_id(entity_type_id)
                {
                    let seed = coord_hash(
                        self.current_tick as i64,
                        victim_id,
                        victim_pos.x as i32,
                        victim_pos.z as i32,
                    );
                    let drops = if let Some(stack) = frog_drop {
                        vec![stack]
                    } else {
                        self.gameplay_data
                            .loot_tables
                            .roll_entity_drop(&key.to_string(), seed)
                    };
                    for stack in drops {
                        self.spawn_item_entity_in(&victim_dim, stack, victim_pos, 10);
                    }
                    if attacker_id.is_some_and(|id| self.entities.player(id).is_some()) {
                        self.spawn_experience_orbs(&victim_dim, victim_pos, 5);
                    }
                }
            }
        }

        DamageOutcome::Applied
    }

    /// Paper `AbstractCubeMob.remove`: split non-tiny dead cubes into `2 + rand(3)` children
    /// at half size (`size / 2`), offset around the parent width and snapped to `y + 0.5`.
    fn spawn_cube_splits(
        &mut self,
        dim: &str,
        kind: MobKind,
        size: u8,
        parent_pos: Vec3,
        parent_id: EntityId,
    ) {
        let half = size / 2;
        if half == 0 {
            return;
        }
        let seed = self.current_tick as i64
            ^ (i64::from(parent_id) << 32)
            ^ i64::from(size)
            ^ parent_pos.x.to_bits() as i64
            ^ parent_pos.z.to_bits() as i64;
        let mut rng = crate::world::noise::LegacyRandomSource::new(seed);
        let count = if kind.is_sulfur_cube() {
            2
        } else {
            2 + rng.next_u32_bounded(3)
        };
        let base = Collider::for_mob(kind, false);
        let offset = base.half_width * f64::from(size);
        for i in 0..count {
            let xd = (i as f32 % 2.0 - 0.5) * offset as f32;
            let zd = ((i / 2) as f32 - 0.5) * offset as f32;
            let pos = Vec3::new(
                parent_pos.x + f64::from(xd),
                parent_pos.y + 0.5,
                parent_pos.z + f64::from(zd),
            );
            let yaw = rng.next_f32() * 360.0;
            let scale = f64::from(half);
            let max_health = kind.cube_max_health(half);
            self.insert_mob(dim, kind, pos, |builder| {
                if let Some(cube) = builder.get_mut::<&mut crate::entity::components::CubeSize>() {
                    cube.0 = half;
                }
                if kind.is_sulfur_cube()
                    && let Some(age) = builder.get_mut::<&mut crate::entity::Ageable>()
                {
                    age.is_baby = true;
                    age.age_ticks = -24_000;
                }
                if let Some(col) = builder.get_mut::<&mut Collider>() {
                    col.half_width = base.half_width * scale;
                    col.height = base.height * scale;
                }
                if let Some(living) = builder.get_mut::<&mut LivingStats>() {
                    living.max_health = max_health;
                    living.health = max_health;
                }
                if let Some(tf) = builder.get_mut::<&mut Transform>() {
                    tf.yaw = yaw;
                    tf.pitch = 0.0;
                    tf.on_ground = false;
                }
                if let Some(controls) = builder.get_mut::<&mut crate::entity::MobControls>() {
                    controls.head_yaw = yaw;
                    controls.body_yaw = yaw;
                    controls.body_control.last_stable_head_yaw = yaw;
                }
                if let Some(state) =
                    builder.get_mut::<&mut crate::entity::components::CubeMobState>()
                {
                    state.move_y_rot = yaw;
                    state.was_on_ground = false;
                }
            });
        }
    }

    /// Resolve the attacker-dependent branch of the vanilla cube loot tables.
    fn frog_kill_drop(&self, attacker: EntityId, victim: EntityId) -> Option<ItemStack> {
        if self
            .entities
            .get_comp::<crate::entity::components::CubeSize>(victim)?
            .0
            != 1
            || self.mob_kind(attacker)?.entity_type_name() != "minecraft:frog"
        {
            return None;
        }
        let name = match self.mob_kind(victim)?.entity_type_name() {
            "minecraft:slime" => "minecraft:slime_ball",
            "minecraft:magma_cube" => match self
                .entities
                .get_comp::<crate::entity::aquatic::AquaticMob>(attacker)?
                .variant
            {
                0 => "minecraft:verdant_froglight",
                2 => "minecraft:pearlescent_froglight",
                _ => "minecraft:ochre_froglight",
            },
            _ => return None,
        };
        ItemStack::from_name(name, 1)
    }

    fn axolotl_support(&mut self, player: EntityId, victim: EntityId, dim: &str) {
        let Some((ident, tf, col)) = self
            .entities
            .query_one_mut::<(&EntityIdentity, &Transform, &Collider)>(player)
        else {
            return;
        };
        if ident.dimension != dim {
            return;
        }
        let body = col.bounding_box(tf.position);
        let area = crate::core::Aabb::new(
            body.min_x - 20.,
            body.min_y - 20.,
            body.min_z - 20.,
            body.max_x + 20.,
            body.max_y + 20.,
            body.max_z + 20.,
        );
        let mut helpers = 0;
        for (ident, tf, col, core, combat, fish) in self.entities.query_mut::<(
            &EntityIdentity,
            &Transform,
            &Collider,
            &MobCore,
            &mut MobCombatTarget,
            &mut crate::entity::aquatic::AquaticMob,
        )>() {
            if combat.target_entity == Some(victim)
                && ident.dimension == dim
                && core.mob_kind.entity_type_name() == "minecraft:axolotl"
            {
                combat.target_entity = None;
                fish.hunting_cooldown = 2400;
                if area.intersects(&col.bounding_box(tf.position)) {
                    helpers += 1;
                }
            }
        }
        if helpers == 0 {
            return;
        }
        let Some(id) =
            crate::core::GameplayTables::global().mob_effect_id("minecraft:regeneration")
        else {
            return;
        };
        let existing = self
            .with_player(player, |p| {
                p.effects.iter().find(|e| e.effect_id == id).cloned()
            })
            .flatten();
        let duration = existing.as_ref().map_or(0, |e| e.duration);
        if (0..2400).contains(&duration) && existing.is_none_or(|e| e.amplifier == 0) {
            self.apply_effect(
                player,
                "minecraft:regeneration",
                (duration + 100 * helpers).min(2400),
                0,
            );
        }
        self.remove_effect(player, "minecraft:mining_fatigue");
    }

    pub(super) async fn handle_player_respawn(&mut self, entity_id: EntityId) {
        // Paper: `if (player.getHealth() > 0.0F) return;` — accept the request whenever the
        // player is dead, even if the `dead` flag was not set (e.g. loaded 0-health state).
        let is_dead = self
            .entity_living(entity_id)
            .is_some_and(|l| l.dead || l.health <= 0.0);
        if !is_dead {
            return;
        }
        let old_dim = self.entity_dimension(entity_id).to_owned();

        // Resolve personal respawn point (bed or charged respawn anchor).
        let saved_respawn = self
            .with_player(entity_id, |p| p.respawn_point.clone())
            .flatten();
        let mut target_dim = "minecraft:overworld".to_owned();
        let mut target_pos = self.overworld_spawn_pos();
        let mut target_yaw = 0.0f32;
        if let Some((rdim, rpos, rangle)) = saved_respawn {
            let state = self.get_world_block_in(&rdim, rpos).await;
            let bname = GameRegistries::global().block_name_from_state(state);
            if bname.as_deref().is_some_and(|n| n.ends_with("_bed"))
                && rdim == crate::world::DIM_OVERWORLD
            {
                target_dim = rdim;
                target_pos = Vec3::new(
                    f64::from(rpos.x) + 0.5,
                    f64::from(rpos.y) + 0.6,
                    f64::from(rpos.z) + 0.5,
                );
                target_yaw = rangle;
            } else if bname.as_deref() == Some("minecraft:respawn_anchor")
                && rdim == crate::world::DIM_THE_NETHER
            {
                let table = crate::core::BlockStateTable::global();
                let props = table.properties(state);
                let charges = props
                    .iter()
                    .find(|(k, _)| k == "charges")
                    .and_then(|(_, v)| v.parse::<u32>().ok())
                    .unwrap_or(0);
                if charges > 0 {
                    if let Some(new_state) = table.state_id(
                        "minecraft:respawn_anchor",
                        &[("charges".to_owned(), (charges - 1).to_string())],
                    ) {
                        self.set_world_block_in(&rdim, rpos, new_state).await;
                    }
                    target_dim = rdim;
                    target_pos = Vec3::new(
                        f64::from(rpos.x) + 0.5,
                        f64::from(rpos.y) + 1.0,
                        f64::from(rpos.z) + 0.5,
                    );
                    target_yaw = rangle;
                } else {
                    if let Some(p) = self.entities.player_mut(entity_id) {
                        p.respawn_point = None;
                    }
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_GAME_EVENT,
                            crate::protocol::packets::encode_game_event(0, 0.0),
                        ),
                    );
                }
            } else {
                // Bed or anchor was destroyed: notify client and fall back to world spawn.
                if let Some(p) = self.entities.player_mut(entity_id) {
                    p.respawn_point = None;
                }
                self.send_to(
                    entity_id,
                    OutboundPacket::new(
                        ids::PLAY_CB_GAME_EVENT,
                        crate::protocol::packets::encode_game_event(0, 0.0),
                    ),
                );
            }
        }

        let mut ev = PlayerRespawnEvent {
            entity_id,
            respawn_pos: target_pos,
        };
        self.events.dispatch(&mut ev);

        let (game_mode_id, portal_cooldown) = {
            let Some((ident, vel, living, player)) = self.entities.query_one_mut::<(
                &mut EntityIdentity,
                &mut Velocity,
                Option<&mut LivingStats>,
                Option<&mut PlayerState>,
            )>(entity_id) else {
                return;
            };
            if let Some(living) = living {
                living.health = living.max_health;
                living.food = 20;
                living.saturation = 5.0;
                living.fall_distance = 0.0;
                living.invulnerable_ticks = 0;
                living.dead = false;
                living.air_supply = 300;
                living.fire_ticks = 0;
                living.ticks_frozen = 0;
                living.drown_timer = 0;
                living.void_timer = 0;
                living.suffocate_timer = 0;
                living.freeze_timer = 0;
            }
            ident.dimension = target_dim.clone();
            vel.0 = Vec3::ZERO;
            if let Some(p) = player {
                p.post_impulse_grace_ticks = 0;
                p.sleeping_pos = None;
                p.sleep_ticks = 0;
                p.fall_flying = false;
                p.fall_flying_ticks = 0;
                p.portal_cooldown = 0;
                (p.game_mode as u8, 0i32)
            } else {
                (0, 0)
            }
        };

        // Rebuild the respawned player's client view in the target dimension: Paper removes and
        // re-adds player chunk tracking on respawn, and the client rebuilds its entity data.
        if old_dim != target_dim {
            self.untrack_and_notify_removed(&old_dim, &[entity_id]);
        }
        if let Some(old) = self.dimensions.get_mut(&old_dim) {
            old.runtime.remove_player_view(entity_id, self.current_tick);
        }
        let Some(target_chunks) = self
            .dimensions
            .get(&target_dim)
            .map(|d| std::sync::Arc::clone(&d.chunks))
        else {
            return;
        };
        let dest_chunk = target_pos.block_pos().chunk_pos();
        if let Some(player) = self.entities.player_mut(entity_id) {
            player.current_chunk = dest_chunk;
            player.movement_window = None;
        }

        if let Ok(dim_ident) = Identifier::parse(&target_dim) {
            let (dimension_type_id, sea_level, is_flat, default_spawn, view_distance) = self
                .dimensions
                .get(&target_dim)
                .map(|d| (d.dimension_type_id, d.sea_level, d.is_flat, d.spawn_pos, 8))
                .unwrap_or((0, 63, false, target_pos, 8));
            let view_distance = self
                .entities
                .player(entity_id)
                .map(|p| p.view_distance)
                .unwrap_or(view_distance);
            let respawn = ClientboundRespawnPacket {
                dimension_type_id,
                dimension: dim_ident.clone(),
                hashed_seed: obfuscate_seed(self.level_data.seed),
                game_type: game_mode_id,
                previous_game_type: game_mode_id as i8,
                is_debug: false,
                is_flat,
                portal_cooldown,
                sea_level,
                data_to_keep: 0,
            };
            self.send_to(
                entity_id,
                OutboundPacket::new(ids::PLAY_CB_RESPAWN, respawn.encode()),
            );
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_DEFAULT_SPAWN_POSITION,
                    crate::protocol::packets::encode_set_default_spawn_position(
                        &dim_ident,
                        default_spawn.block_pos(),
                        0.0,
                        0.0,
                    ),
                ),
            );
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_GAME_EVENT,
                    crate::protocol::packets::encode_game_event(13, 0.0),
                ),
            );
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
                    crate::protocol::packets::encode_set_chunk_cache_center(
                        dest_chunk.x,
                        dest_chunk.z,
                    ),
                ),
            );
            if let Some(dim) = self.dimensions.get_mut(&target_dim) {
                dim.runtime.tickets.add_ticket(
                    crate::world::TicketKind::Portal,
                    dest_chunk,
                    2,
                    1,
                    Some(300),
                    self.current_tick,
                );
                // Empty `sent` set forces the chunk loader to resend every visible chunk.
                dim.runtime.add_player_view(
                    entity_id,
                    dest_chunk,
                    view_distance.clamp(0, 16),
                    std::collections::HashSet::new(),
                );
                dim.runtime.chunk_loader.tick(&target_chunks, &self.net);
            }
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_TIME,
                    crate::protocol::packets::encode_set_time(
                        self.current_tick as i64,
                        self.day_time,
                        1.0,
                    ),
                ),
            );
        }
        self.send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_SET_HEALTH, encode_set_health(20.0, 20, 5.0)),
        );
        self.sync_player_abilities(entity_id);
        // ClientboundRespawnPacket(dataToKeep = 0) drops client-side entity data; resend the
        // player's own metadata (skin layers/pose) and equipment to their own client.
        self.sync_player_metadata_to_self(entity_id);
        self.send_player_position(entity_id, ev.respawn_pos, target_yaw, 0.0);
        self.handle_player_move(entity_id, ev.respawn_pos, Some(target_yaw), Some(0.0), true);
        self.sync_dimension_tracker(&target_dim);
    }
}
