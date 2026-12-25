//! Combat, unified damage (`hurt`), knockback, death, and respawn handlers for `ServerLevel`.

use crate::api::{DamageKind, EntityDamageEvent, PlayerDeathEvent, PlayerRespawnEvent};
use crate::core::{GameRegistries, Identifier, Vec3};
use crate::entity::{EntityId, GameMode, ItemStack, MobKind, knockback_velocity};
use crate::protocol::entity_data::{
    DATA_AGEABLE_BABY, DATA_ZOMBIE_VILLAGER_DATA, EntityDataValue, encode_set_entity_data,
};
use crate::protocol::packets::{
    ClientboundPlayerPositionPacket, ClientboundRespawnPacket, encode_remove_entities,
    encode_set_entity_motion, encode_set_health, ids, obfuscate_seed,
};
use crate::world::noise::coord_hash;

use super::{OutboundPacket, ServerLevel};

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
        let (slot_idx, updated, broken, pos) = {
            let Some(entity) = self.entities.get_mut(&entity_id) else {
                return;
            };
            let pos = entity.transform.position;
            let Some(player) = entity.player.as_mut() else {
                return;
            };
            let idx = explicit_slot.unwrap_or_else(|| player.inventory.selected_slot_index());
            let mut stack = player.inventory.get(idx).clone();
            if stack.is_empty() || stack.components.unbreakable {
                return;
            }
            let max_damage = stack
                .components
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
            let new_damage = (stack.components.damage.unwrap_or(0).max(0) as u32) + amount;
            let broken = new_damage >= max_damage;
            if broken {
                stack = ItemStack::empty();
            } else {
                stack.components.damage = Some(new_damage as i32);
            }
            player.inventory.set(idx, stack.clone());
            (idx, stack, broken, pos)
        };
        let state_id = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .map(|p| p.inventory.next_state_id())
            .unwrap_or(1);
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
            .get(&attacker_id)
            .filter(|entity| {
                entity.living.is_some_and(|living| !living.dead)
                    && entity
                        .player
                        .as_ref()
                        .is_some_and(|player| player.game_mode != GameMode::Spectator)
            })
            .map(|e| (e.dimension.clone(), e.transform.position))
        else {
            return;
        };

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
                    let damage = if let Some(attacker) = self.entities.get_mut(&attacker_id)
                        && let Some(player) = attacker.player.as_mut()
                    {
                        let held = player.inventory.held_item().clone();
                        let props =
                            tables.item_props(if held.is_empty() { 0 } else { held.item_id });
                        let ticks = player.ticks_since_last_attack;
                        player.ticks_since_last_attack = 0;
                        let on_ground = attacker.transform.on_ground;
                        let fall_distance = attacker
                            .living
                            .as_ref()
                            .map(|l| l.fall_distance)
                            .unwrap_or(0.0);
                        let is_crit = !on_ground && fall_distance > 0.0;
                        let (dmg, _) = crate::entity::combat::compute_melee_damage(
                            props.attack_damage.max(1.0),
                            ticks,
                            props.attack_speed,
                            is_crit,
                            false,
                        );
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
            .get(&target_id)
            .map(|e| (e.dimension.clone(), e.transform.position))
        else {
            return;
        };
        if attacker_dim != target_dim || attacker_pos.distance_squared(target_pos) > 36.0 {
            return;
        }
        // Deflect Ghast large fireball when struck by a player.
        if self
            .entities
            .get(&target_id)
            .and_then(|e| e.projectile.as_ref())
            .is_some_and(|p| p.kind == crate::entity::ProjectileKind::LargeFireball)
        {
            let (yaw, pitch) = self
                .entities
                .get(&attacker_id)
                .map(|e| (e.transform.yaw, e.transform.pitch))
                .unwrap_or((0.0, 0.0));
            let deflected = crate::entity::launch_velocity(yaw, pitch, 1.5);
            if let Some(fb) = self.entities.get_mut(&target_id) {
                fb.velocity = deflected;
                fb.dirty_transform = true;
                if let Some(p) = fb.projectile.as_mut() {
                    p.shooter_id = Some(attacker_id);
                }
            }
            return;
        }
        let tables = crate::core::GameplayTables::global();
        let Some(attacker) = self.entities.get_mut(&attacker_id) else {
            return;
        };
        let on_ground = attacker.transform.on_ground;
        let fall_distance = attacker
            .living
            .as_ref()
            .map(|l| l.fall_distance)
            .unwrap_or(0.0);
        let Some(player) = attacker.player.as_mut() else {
            return;
        };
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
        if let Some(living) = self
            .entities
            .get_mut(&attacker_id)
            .and_then(|e| e.living.as_mut())
        {
            let _ = crate::entity::hunger::add_exhaustion(living, 0.1);
        }
        if crit {
            let _ = strength;
            self.broadcast_in_dimension(
                &attacker_dim,
                OutboundPacket::new(
                    ids::PLAY_CB_ANIMATE,
                    crate::protocol::packets::encode_animate(attacker_id, 1),
                ),
            );
        }
        // Sweeping edge: a charged sword strikes nearby entities too.
        let sweep = held_name.ends_with("_sword") && strength > 0.9;
        let did_hurt = self.hurt(target_id, Some(attacker_id), DamageKind::Melee, damage);
        if did_hurt && attacker_survival && !held.is_empty() {
            self.damage_held_weapon(attacker_id, 1);
        }
        if sweep {
            let nearby: Vec<EntityId> = self
                .entities
                .values()
                .filter(|e| {
                    e.id != attacker_id
                        && e.id != target_id
                        && e.dimension == attacker_dim
                        && e.living.is_some()
                        && e.transform.position.distance_squared(target_pos) <= 9.0
                })
                .map(|e| e.id)
                .collect();
            for id in nearby {
                self.hurt(id, Some(attacker_id), DamageKind::Melee, damage * 0.4);
            }
        }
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
        let (can_hurt, victim_pos) = match self.entities.get(&victim_id) {
            Some(e) => {
                let is_invuln_mode = e.player.as_ref().is_some_and(|p| match kind {
                    DamageKind::OutOfWorld => p.game_mode == GameMode::Spectator,
                    _ => matches!(p.game_mode, GameMode::Creative | GameMode::Spectator),
                });
                let fire_immune = matches!(
                    kind,
                    DamageKind::Lava
                        | DamageKind::InFire
                        | DamageKind::OnFire
                        | DamageKind::HotFloor
                ) && e.player.as_ref().is_some_and(|p| {
                    crate::entity::has_effect(&p.effects, "minecraft:fire_resistance")
                });
                let living_ok = e
                    .living
                    .is_some_and(|l| !l.dead && l.invulnerable_ticks == 0);
                (
                    !is_invuln_mode && !fire_immune && living_ok,
                    e.transform.position,
                )
            }
            None => return false,
        };

        if !can_hurt || amount <= 0.0 {
            return false;
        }

        let mut ev = EntityDamageEvent {
            victim_id,
            attacker_id,
            kind,
            amount,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);
        if ev.cancelled || ev.amount <= 0.0 {
            return false;
        }
        let mut ev_amount = ev.amount;
        // Shield blocking (front 180 degrees) and axe disable.
        if kind == DamageKind::Melee
            && let Some(attacker_pos) = attacker_id
                .and_then(|aid| self.entities.get(&aid))
                .map(|e| e.transform.position)
        {
            let victim_yaw = self
                .entities
                .get(&victim_id)
                .map(|e| e.transform.yaw)
                .unwrap_or(0.0);
            let shield_raised = self
                .entities
                .get(&victim_id)
                .and_then(|e| e.player.as_ref())
                .is_some_and(|p| {
                    p.using_item.as_ref().is_some_and(|u| {
                        crate::core::GameRegistries::global()
                            .items
                            .get_key_by_id(u.item_id)
                            .is_some_and(|k| k.to_string() == "minecraft:shield")
                    })
                });
            if shield_raised
                && crate::entity::combat::shield_blocks_attack(
                    victim_yaw,
                    (victim_pos.x, victim_pos.y, victim_pos.z),
                    (attacker_pos.x, attacker_pos.y, attacker_pos.z),
                )
            {
                let attacker_axe = attacker_id
                    .and_then(|aid| self.entities.get(&aid))
                    .and_then(|e| e.player.as_ref())
                    .map(|p| p.inventory.held_item().clone())
                    .is_some_and(|stack| {
                        !stack.is_empty()
                            && crate::core::GameRegistries::global()
                                .items
                                .get_key_by_id(stack.item_id)
                                .is_some_and(|k| k.to_string().ends_with("_axe"))
                    });
                self.broadcast(OutboundPacket::new(
                    ids::PLAY_CB_ENTITY_EVENT,
                    crate::protocol::packets::encode_entity_event(victim_id, 29),
                ));
                if attacker_axe {
                    self.broadcast(OutboundPacket::new(
                        ids::PLAY_CB_ENTITY_EVENT,
                        crate::protocol::packets::encode_entity_event(victim_id, 30),
                    ));
                    if let Some(victim) = self.entities.get_mut(&victim_id)
                        && let Some(p) = victim.player.as_mut()
                    {
                        p.using_item = None;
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
                    let victim_dim = self.entity_dimension(victim_id).to_owned();
                    self.broadcast_in_dimension(
                        &victim_dim,
                        OutboundPacket::new(
                            ids::PLAY_CB_SET_ENTITY_DATA,
                            crate::protocol::entity_data::encode_set_entity_data(
                                victim_id,
                                &[(
                                    crate::protocol::entity_data::DATA_LIVING_FLAGS,
                                    crate::protocol::entity_data::EntityDataValue::Byte(0),
                                )],
                            )
                            .unwrap_or_default(),
                        ),
                    );
                } else {
                    // Damage shield durability.
                    if let Some(victim) = self.entities.get_mut(&victim_id)
                        && let Some(p) = victim.player.as_mut()
                    {
                        let slot = p
                            .using_item
                            .as_ref()
                            .map(|u| u.slot)
                            .unwrap_or(crate::entity::OFFHAND_SLOT);
                        let mut shield = p.inventory.get(slot).clone();
                        let max = shield
                            .components
                            .max_damage
                            .or_else(|| shield.max_damage())
                            .unwrap_or(336);
                        let damage_value = shield.components.damage.unwrap_or(0) + 1;
                        if damage_value >= max {
                            p.inventory.set(slot, ItemStack::empty());
                        } else {
                            shield.components.damage = Some(damage_value);
                            p.inventory.set(slot, shield);
                        }
                    }
                }
                return false;
            }
        }
        match kind {
            DamageKind::Melee
            | DamageKind::Lava
            | DamageKind::InFire
            | DamageKind::Cactus
            | DamageKind::SweetBerryBush
            | DamageKind::HotFloor
            | DamageKind::Explosion
            | DamageKind::LightningBolt => {
                let (armor, toughness, epf, resistance) = match self.entities.get(&victim_id) {
                    Some(entity) => {
                        if let Some(player) = entity.player.as_ref() {
                            let slots = player.inventory.slots();
                            let (armor, toughness) = crate::entity::combat::armor_totals(slots);
                            let mut stacks: Vec<&ItemStack> = Vec::new();
                            for i in [5usize, 6, 7, 8] {
                                stacks.push(&slots[i]);
                            }
                            let epf = crate::entity::combat::protection_epf_for(&stacks, false);
                            let resistance = crate::entity::effect_amplifier(
                                &player.effects,
                                "minecraft:resistance",
                            );
                            (armor, toughness, epf, resistance)
                        } else {
                            (0.0, 0.0, 0, None)
                        }
                    }
                    None => (0.0, 0.0, 0, None),
                };
                let after_armor = crate::entity::combat::apply_armor(ev_amount, armor, toughness);
                let after_ench =
                    crate::entity::combat::apply_enchantment_protection(after_armor, epf);
                ev_amount = crate::entity::combat::apply_resistance(after_ench, resistance);
            }
            DamageKind::Fall => {
                if let Some(entity) = self.entities.get(&victim_id)
                    && let Some(player) = entity.player.as_ref()
                {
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
            | DamageKind::Drown
            | DamageKind::OnFire
            | DamageKind::InWall
            | DamageKind::Freeze => {
                if let Some(entity) = self.entities.get(&victim_id)
                    && let Some(player) = entity.player.as_ref()
                {
                    let resistance =
                        crate::entity::effect_amplifier(&player.effects, "minecraft:resistance");
                    ev_amount = crate::entity::combat::apply_resistance(ev_amount, resistance);
                }
            }
            DamageKind::OutOfWorld => {}
        }
        if ev_amount <= 0.0 {
            return false;
        }

        let damage_type_id = match kind {
            DamageKind::Fall => "minecraft:fall",
            DamageKind::Melee => {
                let attacker_is_player = attacker_id
                    .and_then(|aid| self.entities.get(&aid))
                    .is_some_and(|e| e.player.is_some());
                if attacker_is_player {
                    "minecraft:player_attack"
                } else {
                    "minecraft:mob_attack"
                }
            }
            DamageKind::Generic => "minecraft:generic",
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
            DamageKind::Explosion => "minecraft:explosion",
            DamageKind::LightningBolt => "minecraft:lightning_bolt",
        };
        let exhaustion = self
            .gameplay_data
            .damage_types
            .get(damage_type_id)
            .map(|d| d.exhaustion)
            .unwrap_or(0.0);

        let mut totem_used = false;
        let (new_health, food, saturation, died, player_name, entity_type_id) = {
            let Some(entity) = self.entities.get_mut(&victim_id) else {
                return false;
            };
            let entity_type_id = entity.entity_type_id;
            let Some(living) = entity.living.as_mut() else {
                return false;
            };
            living.health = (living.health - ev_amount).max(0.0);
            let _ = crate::entity::hunger::add_exhaustion(living, 0.1);
            if exhaustion > 0.0 {
                living.saturation = (living.saturation - exhaustion).max(0.0);
            }
            living.invulnerable_ticks = 10;
            let mut died = living.health <= 0.0;
            // Totem of Undying check (mainhand or offhand, bypassed only by void damage).
            if died
                && kind != DamageKind::OutOfWorld
                && let Some(player) = entity.player.as_mut()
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
                    living.health = 1.0;
                    died = false;
                    totem_used = true;
                }
            }
            if died {
                living.dead = true;
            }
            let name = entity.player.as_ref().map(|p| p.name.clone());
            (
                living.health,
                living.food,
                living.saturation,
                died,
                name,
                entity_type_id,
            )
        };

        if totem_used {
            let dim = self.entity_dimension(victim_id).to_owned();
            self.broadcast_in_dimension(
                &dim,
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
            .get(&victim_id)
            .map(|e| e.transform.yaw)
            .unwrap_or(0.0);
        self.broadcast(OutboundPacket::new(
            ids::PLAY_CB_HURT_ANIMATION,
            crate::protocol::packets::encode_hurt_animation(victim_id, victim_yaw),
        ));
        self.broadcast(OutboundPacket::new(
            ids::PLAY_CB_DAMAGE_EVENT,
            crate::protocol::packets::encode_damage_event(
                victim_id,
                0,
                attacker_id,
                attacker_id,
                Some(victim_pos),
            ),
        ));
        if let Some(sound_id) =
            crate::core::GameplayTables::global().sound_event_id("minecraft:entity.player.hurt")
        {
            self.broadcast(OutboundPacket::new(
                ids::PLAY_CB_SOUND,
                crate::protocol::packets::encode_sound(
                    sound_id,
                    0, // master
                    victim_pos,
                    1.0,
                    0.8,
                    self.current_tick as i64,
                ),
            ));
        }

        // HurtByTargetGoal remembers the attacker and wakes nearby zombies of the same class.
        if !died && attacker_id.is_some() {
            let mob_info = self
                .entities
                .get(&victim_id)
                .and_then(|e| e.mob.as_ref().map(|m| (m.mob_kind, e.dimension.clone())));
            if let Some((mob_kind, dim)) = mob_info {
                if matches!(
                    mob_kind,
                    MobKind::Zombie
                        | MobKind::ZombieVillager
                        | MobKind::Drowned
                        | MobKind::Skeleton
                        | MobKind::WitherSkeleton
                        | MobKind::Spider
                ) && let Some(aid) = attacker_id
                    && self.entities.get(&aid).is_some_and(|attacker| {
                        attacker.dimension == dim
                            && attacker.living.is_some_and(|living| !living.dead)
                    })
                {
                    if let Some(mob) = self
                        .entities
                        .get_mut(&victim_id)
                        .and_then(|entity| entity.mob.as_mut())
                    {
                        mob.hurt_by_target = Some(aid);
                        mob.hurt_by_ticks = 300;
                        mob.repath_cooldown = 0;
                    }
                    if matches!(
                        mob_kind,
                        MobKind::Zombie | MobKind::ZombieVillager | MobKind::Drowned
                    ) {
                        for entity in self.entities.values_mut() {
                            if entity.id == victim_id || entity.id == aid || entity.dimension != dim
                            {
                                continue;
                            }
                            let pos = entity.transform.position;
                            if (pos.x - victim_pos.x).abs() > 35.0
                                || (pos.z - victim_pos.z).abs() > 35.0
                                || (pos.y - victim_pos.y).abs() > 10.0
                            {
                                continue;
                            }
                            if let Some(other) = entity.mob.as_mut()
                                && other.mob_kind == mob_kind
                                && other.target_entity.is_none()
                                && other.hurt_by_target.is_none()
                            {
                                other.hurt_by_target = Some(aid);
                                other.hurt_by_ticks = 300;
                                other.repath_cooldown = 0;
                            }
                        }
                    }
                }
                match mob_kind {
                    crate::entity::MobKind::Enderman => {
                        self.anger_enderman(victim_id);
                    }
                    crate::entity::MobKind::ZombifiedPiglin => {
                        for e in self.entities.values_mut() {
                            if e.dimension == dim
                                && e.transform.position.distance_squared(victim_pos) <= 1024.0
                                && let Some(m) = e.mob.as_mut()
                                && m.mob_kind == crate::entity::MobKind::ZombifiedPiglin
                            {
                                m.angry_ticks = 600;
                            }
                        }
                    }
                    crate::entity::MobKind::Pig
                    | crate::entity::MobKind::Cow
                    | crate::entity::MobKind::Sheep
                    | crate::entity::MobKind::Chicken
                    | crate::entity::MobKind::Villager => {
                        if let Some(m) = self
                            .entities
                            .get_mut(&victim_id)
                            .and_then(|e| e.mob.as_mut())
                        {
                            m.panic_ticks = 80; // panic flee timer
                        }
                    }
                    _ => {}
                }
            }
        }

        if kind == DamageKind::Melee
            && let Some(aid) = attacker_id
            && let Some(attacker_pos) = self.entities.get(&aid).map(|e| e.transform.position)
        {
            let kb = knockback_velocity(attacker_pos, victim_pos, 0.4);
            if let Some(victim) = self.entities.get_mut(&victim_id) {
                victim.velocity = kb;
            }
            self.broadcast(OutboundPacket::new(
                ids::PLAY_CB_SET_ENTITY_MOTION,
                encode_set_entity_motion(victim_id, kb),
            ));
        }

        if died {
            if let Some(name) = player_name {
                let mut death_ev = PlayerDeathEvent {
                    entity_id: victim_id,
                    player_name: name.clone(),
                    killer_id: attacker_id,
                    death_message: Some(format!("{name} died")),
                };
                self.events.dispatch(&mut death_ev);
                if let Some(msg) = death_ev.death_message {
                    self.broadcast_system_chat(&msg);
                }
            } else {
                let victim_dim = self.entity_dimension(victim_id).to_owned();
                let villager_data = self
                    .entities
                    .get(&victim_id)
                    .and_then(|entity| entity.mob.as_ref())
                    .filter(|mob| mob.mob_kind == MobKind::Villager)
                    .cloned();
                let infection_chance = zombie_infection_chance(self.level_data.difficulty);
                let infected = villager_data.as_ref().is_some_and(|_| {
                    attacker_id
                        .and_then(|aid| self.entities.get(&aid))
                        .and_then(|entity| entity.mob.as_ref())
                        .is_some_and(|mob| {
                            matches!(
                                mob.mob_kind,
                                MobKind::Zombie | MobKind::ZombieVillager | MobKind::Drowned
                            )
                        })
                        && infection_chance > 0
                        && coord_hash(
                            self.current_tick as i64,
                            victim_id,
                            attacker_id.unwrap_or_default(),
                            victim_pos.x as i32,
                        ) % 100
                            < u64::from(infection_chance)
                });
                self.entities.remove(&victim_id);
                self.broadcast_in_dimension(
                    &victim_dim,
                    OutboundPacket::new(
                        ids::PLAY_CB_REMOVE_ENTITIES,
                        encode_remove_entities(&[victim_id]),
                    ),
                );
                if infected
                    && let Some(villager) = villager_data
                    && let Some(converted_id) =
                        self.spawn_mob_in(&victim_dim, MobKind::ZombieVillager, victim_pos)
                {
                    if let Some(mob) = self
                        .entities
                        .get_mut(&converted_id)
                        .and_then(|entity| entity.mob.as_mut())
                    {
                        mob.villager_profession = villager.villager_profession;
                        mob.villager_level = villager.villager_level;
                        mob.villager_xp = villager.villager_xp;
                        mob.trade_uses = villager.trade_uses;
                        mob.is_baby = villager.is_baby;
                        mob.persistence_required = villager.persistence_required;
                    }
                    let mut metadata = vec![(
                        DATA_ZOMBIE_VILLAGER_DATA,
                        EntityDataValue::VillagerData {
                            villager_type: 2,
                            profession: villager.villager_profession,
                            level: villager.villager_level,
                        },
                    )];
                    if villager.is_baby {
                        metadata.push((DATA_AGEABLE_BABY, EntityDataValue::Boolean(true)));
                    }
                    if let Ok(encoded) = encode_set_entity_data(converted_id, &metadata) {
                        self.broadcast_in_dimension(
                            &victim_dim,
                            OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, encoded),
                        );
                    }
                    return true;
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
                    let drops = self
                        .gameplay_data
                        .loot_tables
                        .roll_entity_drop(&key.to_string(), seed);
                    for stack in drops {
                        self.spawn_item_entity_in(&victim_dim, stack, victim_pos, 10);
                    }
                    // Drop real ExperienceOrb entities on mob death.
                    self.spawn_experience_orbs(&victim_dim, victim_pos, 5);
                }
            }
        }

        true
    }

    pub(super) async fn handle_player_respawn(&mut self, entity_id: EntityId) {
        let is_dead = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.living.as_ref())
            .is_some_and(|l| l.dead);
        if !is_dead {
            return;
        }

        // Resolve personal respawn point (bed or charged respawn anchor).
        let saved_respawn = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| p.respawn_point.clone());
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
                    if let Some(p) = self
                        .entities
                        .get_mut(&entity_id)
                        .and_then(|e| e.player.as_mut())
                    {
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
                if let Some(p) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                {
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
            let Some(entity) = self.entities.get_mut(&entity_id) else {
                return;
            };
            if let Some(living) = entity.living.as_mut() {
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
            if let Some(p) = entity.player.as_mut() {
                p.sleeping_pos = None;
                p.sleep_ticks = 0;
                p.fall_flying = false;
                p.fall_flying_ticks = 0;
            }
            entity.dimension = target_dim.clone();
            entity.velocity = Vec3::ZERO;
            let gm = entity
                .player
                .as_ref()
                .map(|p| p.game_mode as u8)
                .unwrap_or(0);
            let cd = entity
                .player
                .as_ref()
                .map(|p| p.portal_cooldown as i32)
                .unwrap_or(0);
            (gm, cd)
        };

        if let Ok(dim_ident) = Identifier::parse(&target_dim) {
            let (dimension_type_id, sea_level, is_flat) = self
                .dimensions
                .get(&target_dim)
                .map(|d| (d.dimension_type_id, d.sea_level, d.is_flat))
                .unwrap_or((0, 63, false));
            let respawn = ClientboundRespawnPacket {
                dimension_type_id,
                dimension: dim_ident,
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
        }
        self.send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_SET_HEALTH, encode_set_health(20.0, 20, 5.0)),
        );
        let mode = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .map(|p| p.game_mode)
            .unwrap_or(GameMode::Survival);
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_PLAYER_ABILITIES,
                crate::protocol::packets::encode_player_abilities(
                    crate::server::command::abilities_flags(mode),
                    0.05,
                    0.1,
                ),
            ),
        );

        let tp_id = self.next_teleport_id();
        let pos_pkt = ClientboundPlayerPositionPacket {
            teleport_id: tp_id,
            position: ev.respawn_pos,
            delta_movement: Vec3::ZERO,
            yaw: target_yaw,
            pitch: 0.0,
            relative_flags: 0,
        };
        self.send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_PLAYER_POSITION, pos_pkt.encode()),
        );
        self.handle_player_move(entity_id, ev.respawn_pos, Some(target_yaw), Some(0.0), true);
    }
}
