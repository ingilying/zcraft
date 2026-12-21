//! Combat, unified damage (`hurt`), knockback, death, and respawn handlers for `ServerLevel`.

use crate::api::{DamageKind, EntityDamageEvent, PlayerDeathEvent, PlayerRespawnEvent};
use crate::core::{GameRegistries, Identifier, Vec3};
use crate::entity::{EntityId, GameMode, ItemStack, knockback_velocity};
use crate::protocol::packets::{
    ClientboundPlayerPositionPacket, encode_remove_entities, encode_respawn,
    encode_set_entity_motion, encode_set_health, ids,
};
use crate::world::noise::coord_hash;

use super::{OutboundPacket, SPAWN_POS, ServerLevel};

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
            if self.dragon_fight.dragon_entity_id == Some(target_id) {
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
                let is_invuln_mode = e.player.as_ref().is_some_and(|p| {
                    matches!(p.game_mode, GameMode::Creative | GameMode::Spectator)
                });
                let living_ok = e
                    .living
                    .is_some_and(|l| !l.dead && l.invulnerable_ticks == 0);
                (!is_invuln_mode && living_ok, e.transform.position)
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
            DamageKind::Melee => {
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
            DamageKind::Generic => {
                if let Some(entity) = self.entities.get(&victim_id)
                    && let Some(player) = entity.player.as_ref()
                {
                    let resistance =
                        crate::entity::effect_amplifier(&player.effects, "minecraft:resistance");
                    ev_amount = crate::entity::combat::apply_resistance(ev_amount, resistance);
                }
            }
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
        };
        let exhaustion = self
            .gameplay_data
            .damage_types
            .get(damage_type_id)
            .map(|d| d.exhaustion)
            .unwrap_or(0.0);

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
            let died = living.health <= 0.0;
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

        // Hurt-triggered mob reactions: Enderman anger, ZombifiedPiglin pack aggro, passive Panic
        if !died && attacker_id.is_some() {
            let mob_info = self
                .entities
                .get(&victim_id)
                .and_then(|e| e.mob.as_ref().map(|m| (m.mob_kind, e.dimension.clone())));
            if let Some((mob_kind, dim)) = mob_info {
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
                self.entities.remove(&victim_id);
                self.broadcast_in_dimension(
                    &victim_dim,
                    OutboundPacket::new(
                        ids::PLAY_CB_REMOVE_ENTITIES,
                        encode_remove_entities(&[victim_id]),
                    ),
                );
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
                }
            }
        }

        true
    }

    pub(super) fn handle_player_respawn(&mut self, entity_id: EntityId) {
        let is_dead = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.living.as_ref())
            .is_some_and(|l| l.dead);
        if !is_dead {
            return;
        }

        let mut ev = PlayerRespawnEvent {
            entity_id,
            respawn_pos: SPAWN_POS,
        };
        self.events.dispatch(&mut ev);

        let game_mode_id = {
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
            }
            entity.dimension = "minecraft:overworld".to_owned();
            entity.velocity = Vec3::ZERO;
            entity
                .player
                .as_ref()
                .map(|p| p.game_mode as u8)
                .unwrap_or(0)
        };

        if let Ok(overworld) = Identifier::parse("minecraft:overworld") {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_RESPAWN,
                    encode_respawn(&overworld, game_mode_id, 0),
                ),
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
            yaw: 0.0,
            pitch: 0.0,
            relative_flags: 0,
        };
        self.send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_PLAYER_POSITION, pos_pkt.encode()),
        );
        self.handle_player_move(entity_id, ev.respawn_pos, Some(0.0), Some(0.0), true);
    }
}
