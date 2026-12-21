//! Player metadata, pose, equipment and ability synchronization (Phase 5 Steps 3-4).

use crate::entity::{EntityId, GameMode, ItemStack, OFFHAND_SLOT};
use crate::protocol::entity_data::{
    DATA_MAIN_HAND, DATA_POSE, DATA_SHARED_FLAGS, DATA_SKIN_PARTS, EntityDataValue,
    encode_set_entity_data, encode_set_equipment, player_pose, shared_flags,
};
use crate::protocol::packets::{encode_swing_animation, ids};

use super::{ENTITY_TRACKING_RANGE_SQ, OutboundPacket, ServerLevel};

impl ServerLevel {
    /// Sends any non-default persisted player state (game mode, abilities, position, health, XP,
    /// active effects) after initial join packets when restored from `playerdata/<uuid>.dat`.
    pub(super) fn sync_restored_player_state(&mut self, entity_id: EntityId) {
        let Some(entity) = self.entities.get(&entity_id) else {
            return;
        };
        let Some(player) = entity.player.as_ref() else {
            return;
        };
        let mode = player.game_mode;
        let pos = entity.transform.position;
        let yaw = entity.transform.yaw;
        let pitch = entity.transform.pitch;
        let dim = entity.dimension.clone();
        let view_distance = player.view_distance;
        let living = entity.living;
        let xp = (player.xp_progress, player.xp_level, player.total_xp);
        let effects = player.effects.clone();

        if mode != GameMode::Creative {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_GAME_EVENT,
                    crate::protocol::packets::encode_game_event(3, mode.as_f32()),
                ),
            );
            let flags = crate::server::command::abilities_flags(mode);
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_PLAYER_ABILITIES,
                    crate::protocol::packets::encode_player_abilities(flags, 0.05, 0.1),
                ),
            );
        }
        if pos != super::SPAWN_POS || yaw != 0.0 || pitch != 0.0 {
            let tp_id = self.next_teleport_id();
            let pkt = crate::protocol::packets::ClientboundPlayerPositionPacket {
                teleport_id: tp_id,
                position: pos,
                delta_movement: crate::core::Vec3::ZERO,
                yaw,
                pitch,
                relative_flags: 0,
            };
            self.send_to(
                entity_id,
                OutboundPacket::new(ids::PLAY_CB_PLAYER_POSITION, pkt.encode()),
            );
            let saved_chunk = pos.block_pos().chunk_pos();
            let spawn_chunk = super::SPAWN_POS.block_pos().chunk_pos();
            if saved_chunk != spawn_chunk
                && let Some(tx) = self.connections.get(&entity_id).cloned()
            {
                let dim_chunks = self.chunks_for_dimension(&dim);
                super::spawn_chunk_view_stream(
                    dim_chunks,
                    tx,
                    Some(spawn_chunk),
                    saved_chunk,
                    view_distance,
                );
            }
        }
        if let Some(l) = living
            && (l.health != 20.0 || l.food != 20 || (l.saturation - 5.0).abs() > 1e-4)
        {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_HEALTH,
                    crate::protocol::packets::encode_set_health(l.health, l.food, l.saturation),
                ),
            );
        }
        if xp.1 > 0 || xp.2 > 0 || xp.0 > 0.0 {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_EXPERIENCE,
                    crate::protocol::packets::encode_set_experience(xp.0, xp.1, xp.2),
                ),
            );
        }
        for effect in effects {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_UPDATE_MOB_EFFECT,
                    crate::protocol::packets::encode_update_mob_effect(
                        entity_id,
                        effect.effect_id,
                        effect.amplifier,
                        effect.duration,
                        effect.flags,
                    ),
                ),
            );
        }
    }

    pub(super) fn player_equipment(&self, entity_id: EntityId) -> Vec<(u8, ItemStack)> {
        let Some(player) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
        else {
            return Vec::new();
        };
        let inv = &player.inventory;
        vec![
            (0, inv.held_item().clone()),
            (1, inv.get(OFFHAND_SLOT).clone()),
            (2, inv.get(8).clone()), // feet
            (3, inv.get(7).clone()), // legs
            (4, inv.get(6).clone()), // chest
            (5, inv.get(5).clone()), // head
        ]
    }

    pub(super) fn broadcast_player_equipment(&mut self, entity_id: EntityId) {
        let Some((dim, pos)) = self
            .entities
            .get(&entity_id)
            .map(|e| (e.dimension.clone(), e.transform.position))
        else {
            return;
        };
        let slots = self.player_equipment(entity_id);
        if slots.is_empty() {
            return;
        }
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_SET_EQUIPMENT,
            encode_set_equipment(entity_id, &slots),
        );
        self.broadcast_within_range_in_dimension(
            &dim,
            pos,
            entity_id,
            ENTITY_TRACKING_RANGE_SQ,
            pkt,
        );
    }

    pub(super) fn broadcast_player_equipment_to_others(&mut self, entity_id: EntityId) {
        self.broadcast_player_equipment(entity_id);
    }

    fn broadcast_player_metadata(
        &mut self,
        entity_id: EntityId,
        entries: &[(u8, EntityDataValue)],
    ) {
        let Some((dim, pos)) = self
            .entities
            .get(&entity_id)
            .map(|e| (e.dimension.clone(), e.transform.position))
        else {
            return;
        };
        let Ok(body) = encode_set_entity_data(entity_id, entries) else {
            return;
        };
        let pkt = OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body);
        self.broadcast_within_range_in_dimension(
            &dim,
            pos,
            entity_id,
            ENTITY_TRACKING_RANGE_SQ,
            pkt,
        );
    }

    fn player_pose_entries(&self, entity_id: EntityId) -> Option<Vec<(u8, EntityDataValue)>> {
        let player = self.entities.get(&entity_id)?.player.as_ref()?;
        Some(vec![
            (
                DATA_SHARED_FLAGS,
                EntityDataValue::Byte(shared_flags(false, player.sneaking, player.sprinting)),
            ),
            (
                DATA_POSE,
                EntityDataValue::Pose(player_pose(player.sneaking)),
            ),
        ])
    }

    pub(super) fn handle_client_info(
        &mut self,
        entity_id: EntityId,
        skin_parts: u8,
        main_hand: u8,
    ) {
        let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        else {
            return;
        };
        player.skin_parts = skin_parts;
        player.main_hand = main_hand;
        self.broadcast_player_metadata(
            entity_id,
            &[
                (DATA_SKIN_PARTS, EntityDataValue::Byte(skin_parts)),
                (DATA_MAIN_HAND, EntityDataValue::HumanoidArm(main_hand)),
            ],
        );
        self.broadcast_player_equipment_to_others(entity_id);
    }

    pub(super) fn handle_player_input(&mut self, entity_id: EntityId, flags: u8) {
        let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        else {
            return;
        };
        let sneaking = flags & 0x20 != 0;
        let sprinting = flags & 0x40 != 0;
        if player.sneaking == sneaking && player.sprinting == sprinting {
            return;
        }
        player.sneaking = sneaking;
        player.sprinting = sprinting;
        if let Some(entries) = self.player_pose_entries(entity_id) {
            self.broadcast_player_metadata(entity_id, &entries);
        }
    }

    pub(super) fn handle_player_command_state(
        &mut self,
        entity_id: EntityId,
        action: i32,
        data: i32,
    ) {
        let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        else {
            return;
        };
        match action {
            1 => player.sprinting = true,
            2 => player.sprinting = false,
            6 => {
                let _ = data;
                player.flying = true;
            }
            _ => {}
        }
        if let Some(entries) = self.player_pose_entries(entity_id) {
            self.broadcast_player_metadata(entity_id, &entries);
        }
    }

    pub(super) fn handle_player_punch(&mut self, entity_id: EntityId) {
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            player.ticks_since_last_attack = 0;
        }
        let Some((dim, pos)) = self
            .entities
            .get(&entity_id)
            .map(|e| (e.dimension.clone(), e.transform.position))
        else {
            return;
        };
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_SWING_ANIMATION,
            encode_swing_animation(entity_id, 0, 1, 6),
        );
        self.broadcast_within_range_in_dimension(
            &dim,
            pos,
            entity_id,
            ENTITY_TRACKING_RANGE_SQ,
            pkt,
        );
    }

    pub(super) fn handle_player_abilities(&mut self, entity_id: EntityId, flags: u8) {
        let Some(entity) = self.entities.get_mut(&entity_id) else {
            return;
        };
        let Some(player) = entity.player.as_mut() else {
            return;
        };
        let can_fly = matches!(player.game_mode, GameMode::Creative | GameMode::Spectator);
        if can_fly {
            player.flying = flags & 0x02 != 0;
        } else {
            player.flying = false;
        }
        if player.flying
            && let Some(living) = entity.living.as_mut()
        {
            living.fall_distance = 0.0;
        }
    }
}

impl ServerLevel {
    pub(super) async fn handle_use_item(
        &mut self,
        entity_id: EntityId,
        hand: i32,
        _sequence: i32,
        _y_rot: f32,
        _x_rot: f32,
    ) {
        let Some(entity) = self.entities.get_mut(&entity_id) else {
            return;
        };
        let Some(player) = entity.player.as_mut() else {
            return;
        };
        let slot = if hand == 1 {
            OFFHAND_SLOT
        } else {
            player.inventory.selected_slot_index()
        };
        let stack = player.inventory.get(slot).clone();
        if stack.is_empty() {
            return;
        }
        let name = crate::core::GameRegistries::global()
            .items
            .get_key_by_id(stack.item_id)
            .map(ToString::to_string)
            .unwrap_or_default();
        let props = crate::core::GameplayTables::global().item_props(stack.item_id);
        let throwable = match name.as_str() {
            "minecraft:snowball" => Some(crate::entity::ProjectileKind::Snowball),
            "minecraft:egg" => Some(crate::entity::ProjectileKind::Egg),
            "minecraft:ender_pearl" => Some(crate::entity::ProjectileKind::EnderPearl),
            "minecraft:splash_potion" => Some(crate::entity::ProjectileKind::SplashPotion),
            _ => None,
        };
        if let Some(kind) = throwable {
            let potion = stack.components.potion_id.clone();
            let survival = player.game_mode == crate::entity::GameMode::Survival;
            if survival {
                let mut new_stack = stack.clone();
                new_stack.split(1);
                player.inventory.set(slot, new_stack.clone());
                let state_id = player.inventory.next_state_id();
                let pkt = crate::protocol::packets::encode_container_set_slot(
                    0,
                    state_id,
                    slot as i16,
                    &new_stack,
                );
                let _ = pkt;
            }
            self.spawn_projectile(Some(entity_id), kind, 1.5, 0.0, potion);
            self.sync_inventory(entity_id);
            self.broadcast_player_equipment(entity_id);
            return;
        }
        if name == "minecraft:shield" && player.shield_cooldown_ticks > 0 {
            return;
        }
        let usable = props.eat_ticks > 0
            || props.nutrition > 0
            || matches!(
                name.as_str(),
                "minecraft:shield" | "minecraft:bow" | "minecraft:potion"
            );
        if !usable {
            return;
        }
        player.using_item = Some(crate::entity::UsingItem {
            hand,
            slot,
            item_id: stack.item_id,
            ticks: 0,
        });
        let flag = if hand == 1 { 0x02 } else { 0x01 };
        if let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
            entity_id,
            &[(
                crate::protocol::entity_data::DATA_LIVING_FLAGS,
                crate::protocol::entity_data::EntityDataValue::Byte(flag),
            )],
        ) {
            self.broadcast(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
        }
    }

    pub(super) fn handle_release_use(&mut self, entity_id: EntityId) {
        let using = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .and_then(|p| p.using_item.take());
        if using.is_none() {
            return;
        }
        let flag_pkt = crate::protocol::entity_data::encode_set_entity_data(
            entity_id,
            &[(
                crate::protocol::entity_data::DATA_LIVING_FLAGS,
                crate::protocol::entity_data::EntityDataValue::Byte(0),
            )],
        )
        .map(|body| OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body))
        .ok();
        if let Some(pkt) = flag_pkt {
            self.broadcast(pkt);
        }
        if let Some(using) = using {
            let name = crate::core::GameRegistries::global()
                .items
                .get_key_by_id(using.item_id)
                .map(ToString::to_string)
                .unwrap_or_default();
            if name == "minecraft:bow" && using.ticks >= 3 {
                let charge = (using.ticks.min(20) as f32) / 20.0;
                let _ = using.hand;
                self.fire_bow_arrow(entity_id, charge, using.hand);
            }
        }
    }

    pub(super) fn fire_bow_arrow(&mut self, entity_id: EntityId, charge: f32, hand: i32) {
        let charge = charge.clamp(0.0, 1.0);
        let (bow_slot, bow_stack, is_survival) = {
            let Some(player) = self
                .entities
                .get(&entity_id)
                .and_then(|e| e.player.as_ref())
            else {
                return;
            };
            let slot = if hand == 1 {
                OFFHAND_SLOT
            } else {
                player.inventory.selected_slot_index()
            };
            (
                slot,
                player.inventory.get(slot).clone(),
                player.game_mode == GameMode::Survival,
            )
        };
        let power_lvl =
            crate::entity::mining::enchantment_level(&bow_stack, "minecraft:power").unwrap_or(0);
        let infinity = crate::entity::mining::enchantment_level(&bow_stack, "minecraft:infinity")
            .is_some_and(|l| l > 0);
        if is_survival {
            let arrow_id = crate::core::GameRegistries::global().item_id("minecraft:arrow");
            if let Some(aid) = arrow_id
                && let Some(player) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
            {
                let found_slot = (0..crate::entity::PLAYER_INVENTORY_SLOTS)
                    .find(|&idx| player.inventory.get(idx).item_id == aid);
                let Some(arrow_slot) = found_slot else {
                    if !infinity {
                        return;
                    }
                    // Infinity still requires at least 1 arrow in vanilla, unless none needed
                    return;
                };
                if !infinity {
                    let mut arrow_stack = player.inventory.get(arrow_slot).clone();
                    arrow_stack.split(1);
                    player.inventory.set(arrow_slot, arrow_stack);
                }
            }
            self.damage_inventory_slot(entity_id, Some(bow_slot), 1);
            self.sync_inventory(entity_id);
        }
        let speed = f64::from(charge.max(0.1)) * 3.0;
        let power_mult = if power_lvl > 0 {
            1.0 + 0.25 * f32::from(power_lvl + 1)
        } else {
            1.0
        };
        let damage = (charge * 6.0 * power_mult).max(1.0);
        self.spawn_projectile(
            Some(entity_id),
            crate::entity::ProjectileKind::Arrow,
            speed,
            damage,
            None,
        );
    }

    pub(super) fn tick_player_survival(&mut self) {
        use crate::entity::ActiveEffect;
        use crate::entity::hunger;
        let ids: Vec<EntityId> = self
            .entities
            .values()
            .filter(|e| e.player.is_some())
            .map(|e| e.id)
            .collect();
        let mut health_packets: Vec<(EntityId, Vec<u8>)> = Vec::new();
        let mut expired_effects: Vec<(EntityId, u32)> = Vec::new();
        let mut pose_updates: Vec<EntityId> = Vec::new();
        let mut starve_ids: Vec<EntityId> = Vec::new();
        let mut cancel_use: Vec<EntityId> = Vec::new();
        let mut completed_use: Vec<(EntityId, usize, Vec<u8>)> = Vec::new();
        let mut potion_uses: Vec<(EntityId, Option<String>)> = Vec::new();
        let mut periodic_effects: Vec<(EntityId, String, i32)> = Vec::new();

        for id in ids {
            let Some(entity) = self.entities.get_mut(&id) else {
                continue;
            };
            let Some(player) = entity.player.as_mut() else {
                continue;
            };
            player.ticks_since_last_attack = player.ticks_since_last_attack.saturating_add(1);
            player.shield_cooldown_ticks = player.shield_cooldown_ticks.saturating_sub(1);

            // Status effect duration countdown.
            let mut retained: Vec<ActiveEffect> = Vec::with_capacity(player.effects.len());
            for mut effect in player.effects.drain(..) {
                if effect.tick() {
                    if effect.duration > 0
                        && let Some(name) =
                            crate::core::GameplayTables::global().mob_effect_name(effect.effect_id)
                    {
                        let interval = (50 >> effect.amplifier.clamp(0, 6)).max(1);
                        if effect.duration % interval == 0 {
                            periodic_effects.push((id, name.to_owned(), effect.amplifier));
                        }
                    }
                    retained.push(effect);
                } else {
                    expired_effects.push((id, effect.effect_id));
                }
            }
            player.effects = retained;

            // Active item use (eating/bow/shield).
            if let Some(mut using) = player.using_item.take() {
                let stack = player.inventory.get(using.slot).clone();
                if stack.is_empty() || stack.item_id != using.item_id {
                    cancel_use.push(id);
                } else {
                    using.ticks = using.ticks.saturating_add(1);
                    let props = crate::core::GameplayTables::global().item_props(stack.item_id);
                    let name = crate::core::GameRegistries::global()
                        .items
                        .get_key_by_id(stack.item_id)
                        .map(ToString::to_string)
                        .unwrap_or_default();
                    let finish = (props.nutrition > 0 || name.contains("potion"))
                        && props.eat_ticks > 0
                        && using.ticks >= u32::from(props.eat_ticks);
                    if finish {
                        let living = entity.living.get_or_insert_with(Default::default);
                        if props.nutrition > 0 {
                            hunger::eat_food(living, props.nutrition, props.saturation);
                        }
                        let consumes_item =
                            matches!(player.game_mode, GameMode::Survival | GameMode::Adventure);
                        let mut new_stack = stack.clone();
                        if consumes_item {
                            new_stack.split(1);
                            if name == "minecraft:potion"
                                && let Some(bottle) =
                                    ItemStack::from_name("minecraft:glass_bottle", 1)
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
                        completed_use.push((id, using.slot, slot_pkt));
                        let health_pkt = crate::protocol::packets::encode_set_health(
                            living.health,
                            living.food,
                            living.saturation,
                        );
                        health_packets.push((id, health_pkt));
                        // Potion effect application hook.
                        if name.contains("potion") {
                            potion_uses.push((id, stack.components.potion_id.clone()));
                        }
                    } else {
                        player.using_item = Some(using);
                    }
                }
            }

            let Some(living) = entity.living.as_mut() else {
                continue;
            };
            let mut health_changed = false;
            while living.exhaustion >= hunger::EXHAUSTION_THRESHOLD {
                hunger::add_exhaustion(living, 0.0);
                health_changed = true;
            }
            if let Some(interval) = hunger::regen_interval(living.food, living.saturation) {
                player.regen_timer = player.regen_timer.saturating_add(1);
                if player.regen_timer >= interval {
                    player.regen_timer = 0;
                    if living.health < living.max_health && living.health > 0.0 {
                        living.health = (living.health + 1.0).min(living.max_health);
                        hunger::add_exhaustion(living, 6.0);
                        health_changed = true;
                    }
                }
            } else {
                player.regen_timer = 0;
            }
            if hunger::should_starve(living, &mut player.starve_timer) && living.health > 1.0 {
                starve_ids.push(id);
            }
            if living.food <= 6 && player.sprinting {
                player.sprinting = false;
                pose_updates.push(id);
            }
            if health_changed {
                health_packets.push((
                    id,
                    crate::protocol::packets::encode_set_health(
                        living.health,
                        living.food,
                        living.saturation,
                    ),
                ));
            }
        }

        let mut wither_targets = Vec::new();
        for (id, name, amplifier) in periodic_effects {
            match name.as_str() {
                "minecraft:regeneration" => {
                    let (health, food, sat) = {
                        let Some(entity) = self.entities.get_mut(&id) else {
                            continue;
                        };
                        let Some(living) = entity.living.as_mut() else {
                            continue;
                        };
                        living.health = (living.health + 1.0).min(living.max_health);
                        (living.health, living.food, living.saturation)
                    };
                    self.send_to(
                        id,
                        OutboundPacket::new(
                            ids::PLAY_CB_SET_HEALTH,
                            crate::protocol::packets::encode_set_health(health, food, sat),
                        ),
                    );
                }
                "minecraft:poison" => {
                    let (health, food, sat) = {
                        let Some(entity) = self.entities.get_mut(&id) else {
                            continue;
                        };
                        let Some(living) = entity.living.as_mut() else {
                            continue;
                        };
                        if living.health > 1.0 {
                            living.health =
                                (living.health - f32::from((amplifier + 1).min(4) as i8)).max(1.0);
                        }
                        (living.health, living.food, living.saturation)
                    };
                    self.send_to(
                        id,
                        OutboundPacket::new(
                            ids::PLAY_CB_SET_HEALTH,
                            crate::protocol::packets::encode_set_health(health, food, sat),
                        ),
                    );
                }
                "minecraft:wither" => wither_targets.push((id, amplifier)),
                "minecraft:hunger" => {
                    if let Some(living) = self.entities.get_mut(&id).and_then(|e| e.living.as_mut())
                    {
                        crate::entity::hunger::add_exhaustion(living, 0.5);
                    }
                }
                _ => {}
            }
        }
        for (id, amplifier) in wither_targets {
            self.hurt(
                id,
                None,
                crate::api::DamageKind::Generic,
                (amplifier + 1).max(1) as f32,
            );
        }
        for (id, body) in health_packets {
            self.send_to(id, OutboundPacket::new(ids::PLAY_CB_SET_HEALTH, body));
        }
        for (id, effect_id) in expired_effects {
            let pkt = OutboundPacket::new(
                ids::PLAY_CB_REMOVE_MOB_EFFECT,
                crate::protocol::packets::encode_remove_mob_effect(id, effect_id),
            );
            self.broadcast(pkt);
        }
        for id in cancel_use {
            if let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
                id,
                &[(
                    crate::protocol::entity_data::DATA_LIVING_FLAGS,
                    crate::protocol::entity_data::EntityDataValue::Byte(0),
                )],
            ) {
                self.broadcast(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
            }
        }
        for (id, potion) in potion_uses {
            self.apply_potion_effects_for_use(id, potion);
        }
        for (id, _slot, slot_pkt) in completed_use {
            self.send_to(
                id,
                OutboundPacket::new(ids::PLAY_CB_CONTAINER_SET_SLOT, slot_pkt),
            );
            self.broadcast(OutboundPacket::new(
                ids::PLAY_CB_ENTITY_EVENT,
                crate::protocol::packets::encode_entity_event(id, 9),
            ));
            if let Some(sound_id) =
                crate::core::GameplayTables::global().sound_event_id("minecraft:entity.player.burp")
            {
                let pos = self.player_pos(id);
                self.broadcast(OutboundPacket::new(
                    ids::PLAY_CB_SOUND,
                    crate::protocol::packets::encode_sound(sound_id, 0, pos, 0.5, 1.0, 0),
                ));
            }
            self.broadcast_player_equipment(id);
            if let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
                id,
                &[(
                    crate::protocol::entity_data::DATA_LIVING_FLAGS,
                    crate::protocol::entity_data::EntityDataValue::Byte(0),
                )],
            ) {
                self.broadcast(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
            }
        }
        for id in starve_ids {
            self.hurt(id, None, crate::api::DamageKind::Generic, 1.0);
        }
        for id in pose_updates {
            if let Some(entries) = self.player_pose_entries(id) {
                let body = crate::protocol::entity_data::encode_set_entity_data(id, &entries)
                    .unwrap_or_default();
                self.broadcast(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
            }
        }
    }

    pub(super) fn handle_player_interact(
        &mut self,
        entity_id: EntityId,
        target_id: EntityId,
        hand: i32,
    ) {
        use crate::core::GameRegistries;
        use crate::entity::{ItemStack, MobKind};

        let held_info = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| {
                let slot = if hand == 1 {
                    OFFHAND_SLOT
                } else {
                    p.inventory.selected_slot_index()
                };
                let stack = p.inventory.get(slot);
                (!stack.is_empty()).then_some((slot, stack.item_id))
            });
        let Some((held_slot, item_id)) = held_info else {
            return;
        };
        let regs = GameRegistries::global();
        let Some(item_ident) = regs.items.get_key_by_id(item_id) else {
            return;
        };
        let item_name_owned = item_ident.to_string();
        let item_name = item_name_owned.as_str();
        let Some((target_dim, target_pos, mob_kind, is_baby, sheared)) =
            self.entities.get(&target_id).and_then(|e| {
                let m = e.mob.as_ref()?;
                Some((
                    e.dimension.clone(),
                    e.transform.position,
                    m.mob_kind,
                    m.is_baby,
                    m.sheared,
                ))
            })
        else {
            return;
        };

        // 1. Piglin bartering with gold_ingot -> drops ender_pearl
        if mob_kind == MobKind::Piglin && item_name == "minecraft:gold_ingot" {
            self.consume_held_item(entity_id, held_slot);
            if let Some(pearl_id) = regs.item_id("minecraft:ender_pearl") {
                self.spawn_item_entity_in(&target_dim, ItemStack::new(pearl_id, 1), target_pos, 10);
            }
            return;
        }

        // 2. Shearing a sheep -> drops white_wool
        if mob_kind == MobKind::Sheep && !is_baby && !sheared && item_name == "minecraft:shears" {
            if let Some(m) = self
                .entities
                .get_mut(&target_id)
                .and_then(|e| e.mob.as_mut())
            {
                m.sheared = true;
            }
            if let Some(wool_id) = regs.item_id("minecraft:white_wool") {
                self.spawn_item_entity_in(&target_dim, ItemStack::new(wool_id, 2), target_pos, 10);
            }
            return;
        }

        // 3. Feeding / breeding passive animals (marks persistent + spawns baby if partner in love)
        if !is_baby && mob_kind.tempt_item_names().contains(&item_name) {
            self.consume_held_item(entity_id, held_slot);
            if let Some(m) = self
                .entities
                .get_mut(&target_id)
                .and_then(|e| e.mob.as_mut())
            {
                m.love_ticks = 600;
                m.persistence_required = true;
            }
            // Check for another nearby adult of same kind in love
            let partner_id = self
                .entities
                .values()
                .find(|e| {
                    e.id != target_id
                        && e.dimension == target_dim
                        && e.transform.position.distance_squared(target_pos) <= 64.0
                        && e.mob.as_ref().is_some_and(|m| {
                            m.mob_kind == mob_kind && !m.is_baby && m.love_ticks > 0
                        })
                })
                .map(|e| e.id);
            if let Some(pid) = partner_id {
                if let Some(m) = self.entities.get_mut(&pid).and_then(|e| e.mob.as_mut()) {
                    m.love_ticks = 0;
                }
                if let Some(m) = self
                    .entities
                    .get_mut(&target_id)
                    .and_then(|e| e.mob.as_mut())
                {
                    m.love_ticks = 0;
                }
                self.spawn_baby_mob(&target_dim, mob_kind, target_pos);
            }
        }
    }

    fn consume_held_item(&mut self, entity_id: EntityId, slot: usize) {
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            && player.game_mode != crate::entity::GameMode::Creative
        {
            let mut stack = player.inventory.get(slot).clone();
            if stack.count > 1 {
                stack.count -= 1;
                player.inventory.set(slot, stack);
            } else {
                player
                    .inventory
                    .set(slot, crate::entity::ItemStack::empty());
            }
        }
        self.sync_inventory(entity_id);
    }
}

impl ServerLevel {
    pub(super) fn handle_swap_hands(&mut self, entity_id: EntityId) {
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            let main = player.inventory.selected_slot_index();
            let a = player.inventory.get(main).clone();
            let b = player.inventory.get(OFFHAND_SLOT).clone();
            player.inventory.set(main, b);
            player.inventory.set(OFFHAND_SLOT, a);
        }
        self.sync_inventory(entity_id);
        self.broadcast_player_equipment(entity_id);
    }
}
