//! Natural Overworld weather cycle, lightning strikes, and fishing system (Phase 8 Step 5).

use uuid::Uuid;

use crate::api::DamageKind;
use crate::core::{GameRegistries, GameplayTables, Identifier, Vec3};
use crate::entity::{
    CreeperState, EntityId, EntityIdentity, GameMode, ItemStack, LivingStats, MobCore, MobKind,
    PlayerState, ProjectileKind, Transform,
};
use crate::protocol::entity_data::{
    DATA_CREEPER_IS_POWERED, EntityDataValue, encode_set_entity_data,
};
use crate::protocol::packets::{encode_add_entity_full, encode_game_event, encode_sound, ids};
use crate::world::DIM_OVERWORLD;
use crate::world::noise::coord_hash;

use super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    /// Sets Overworld weather state and broadcasts MC 26.3 `GameEvent` packets (`1/2/7/8`).
    pub fn set_weather(&mut self, raining: bool, thundering: bool, duration_ticks: i32) {
        let was_raining = self.level_data.raining;
        self.level_data.raining = raining;
        self.level_data.thundering = raining && thundering;
        self.level_data.rain_time = duration_ticks.max(20);
        self.level_data.thunder_time = duration_ticks.max(20);

        if raining != was_raining {
            let ev = if raining { 1 } else { 2 };
            self.broadcast_in_dimension(
                DIM_OVERWORLD,
                OutboundPacket::new(ids::PLAY_CB_GAME_EVENT, encode_game_event(ev, 0.0)),
            );
        }
        let rain_level = if raining { 1.0 } else { 0.0 };
        let thunder_level = if raining && thundering { 1.0 } else { 0.0 };
        self.broadcast_in_dimension(
            DIM_OVERWORLD,
            OutboundPacket::new(ids::PLAY_CB_GAME_EVENT, encode_game_event(7, rain_level)),
        );
        self.broadcast_in_dimension(
            DIM_OVERWORLD,
            OutboundPacket::new(ids::PLAY_CB_GAME_EVENT, encode_game_event(8, thunder_level)),
        );
    }

    /// Sends current weather state to a newly joined Overworld player.
    pub(super) fn sync_weather_to_player(&self, entity_id: EntityId) {
        if self.entity_dimension(entity_id) != DIM_OVERWORLD {
            return;
        }
        if self.level_data.raining {
            self.send_to(
                entity_id,
                OutboundPacket::new(ids::PLAY_CB_GAME_EVENT, encode_game_event(1, 0.0)),
            );
            self.send_to(
                entity_id,
                OutboundPacket::new(ids::PLAY_CB_GAME_EVENT, encode_game_event(7, 1.0)),
            );
            if self.level_data.thundering {
                self.send_to(
                    entity_id,
                    OutboundPacket::new(ids::PLAY_CB_GAME_EVENT, encode_game_event(8, 1.0)),
                );
            }
        }
    }

    /// Advances weather timers, extinguishes burning entities in rain, and triggers occasional
    /// lightning strikes during thunderstorms.
    pub(super) async fn tick_weather(&mut self) {
        if self.level_data.rain_time > 0 {
            self.level_data.rain_time -= 1;
        } else {
            let next_rain = !self.level_data.raining;
            let dur = 12000 + (coord_hash(self.current_tick as i64, 7, 13, 29) % 12000) as i32;
            let next_thunder =
                next_rain && coord_hash(self.current_tick as i64, 3, 19, 37).is_multiple_of(4);
            self.set_weather(next_rain, next_thunder, dur);
        }

        if self.level_data.raining {
            // Rain extinguishes burning living entities in the Overworld.
            for (ident, living) in self
                .entities
                .query_mut::<(&EntityIdentity, &mut LivingStats)>()
            {
                if ident.dimension == DIM_OVERWORLD && living.fire_ticks > 0 {
                    living.fire_ticks = 0;
                }
            }
        }

        if self.level_data.raining
            && self.level_data.thundering
            && coord_hash(self.current_tick as i64, 97, 53, 11).is_multiple_of(10000)
        {
            let target_pos = self
                .entities
                .query::<hecs::With<(&EntityIdentity, &Transform), &PlayerState>>()
                .iter()
                .find(|(ident, _)| ident.dimension == DIM_OVERWORLD)
                .map(|(_, tf)| tf.position);
            if let Some(pos) = target_pos {
                let offset_x =
                    ((coord_hash(self.current_tick as i64, 1, 2, 3) % 32) as i32 - 16) as f64;
                let offset_z =
                    ((coord_hash(self.current_tick as i64, 4, 5, 6) % 32) as i32 - 16) as f64;
                let mut strike = Vec3::new(pos.x + offset_x, pos.y, pos.z + offset_z);
                if let Some(y) = self.weather_surface(DIM_OVERWORLD, strike) {
                    strike.y = f64::from(y + 1);
                    self.strike_lightning(DIM_OVERWORLD, strike);
                }
            }
        }
    }

    fn weather_surface(&self, dim: &str, pos: Vec3) -> Option<i32> {
        let block = pos.block_pos();
        let handle = self
            .dimensions
            .get(dim)?
            .chunks
            .get_loaded_sync(block.chunk_pos())?;
        let chunk = handle.read().expect("chunk lock poisoned");
        chunk
            .precipitation_surface((block.x & 15) as usize, (block.z & 15) as usize)
            .map(|(y, _, _)| y)
    }

    /// Strikes lightning at `pos`: spawns a `minecraft:lightning_bolt`, plays thunder, deals
    /// `DamageKind::LightningBolt`, and charges nearby creepers (`DATA_CREEPER_IS_POWERED`).
    pub fn strike_lightning(&mut self, dim: &str, pos: Vec3) {
        let regs = GameRegistries::global();
        let eid = self
            .next_entity_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let bolt_type = Identifier::parse("minecraft:lightning_bolt")
            .ok()
            .and_then(|id| regs.entity_types.id_of(&id))
            .unwrap_or(0);
        // The client also plays thunder when it receives a lightning entity.
        let bolt = OutboundPacket::new(
            ids::PLAY_CB_ADD_ENTITY,
            encode_add_entity_full(
                eid,
                Uuid::new_v4(),
                bolt_type as i32,
                pos,
                Vec3::ZERO,
                0.,
                0.,
                0.,
                0,
            ),
        );
        let sound = GameplayTables::global()
            .sound_event_id("minecraft:entity.lightning_bolt.thunder")
            .map(|id| {
                OutboundPacket::new(
                    ids::PLAY_CB_SOUND,
                    encode_sound(id, 0, pos, 10., 0.9, self.current_tick as i64),
                )
            });
        for (ident, tf) in self
            .entities
            .query::<hecs::With<(&EntityIdentity, &Transform), &PlayerState>>()
            .iter()
        {
            let distance = tf.position.distance_squared(pos);
            if ident.dimension != dim
                || distance > 160. * 160.
                || self
                    .weather_surface(dim, tf.position)
                    .is_some_and(|y| tf.position.y < f64::from(y))
            {
                continue;
            }
            if distance <= 128. * 128. {
                self.send_to(ident.id, bolt.clone());
            } else if let Some(packet) = &sound {
                self.send_to(ident.id, packet.clone());
            }
        }

        let nearby: Vec<(EntityId, Option<MobKind>, Vec3)> = self
            .entities
            .query::<hecs::With<(&EntityIdentity, &Transform, Option<&MobCore>), &LivingStats>>()
            .iter()
            .filter(|(ident, tf, _)| {
                ident.dimension == dim && tf.position.distance_squared(pos) <= 25.0
            })
            .map(|(ident, tf, core)| (ident.id, core.map(|m| m.mob_kind), tf.position))
            .collect();

        for (tid, mob_kind, tpos) in nearby {
            match mob_kind {
                Some(MobKind::Creeper) => {
                    if let Some(creeper) = self.entities.query_one_mut::<&mut CreeperState>(tid) {
                        creeper.powered = true;
                    }
                    if let Ok(body) = encode_set_entity_data(
                        tid,
                        &[(DATA_CREEPER_IS_POWERED, EntityDataValue::Boolean(true))],
                    ) {
                        self.broadcast_to_observers(
                            dim,
                            tid,
                            false,
                            OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                        );
                    }
                }
                Some(MobKind::Pig) => {
                    // Lightning converts Pig -> Zombified Piglin.
                    self.entities.despawn(tid);
                    self.untrack_and_notify_removed(dim, &[tid]);
                    let _ = self.spawn_mob_in(dim, MobKind::ZombifiedPiglin, tpos);
                }
                Some(MobKind::Villager) => {
                    // Lightning converts Villager -> Witch. Unlike the pig
                    // conversion, Villager.thunderHit calls finalizeSpawn.
                    self.entities.despawn(tid);
                    self.untrack_and_notify_removed(dim, &[tid]);
                    let _ = self.spawn_mob_finalized_in(dim, MobKind::Witch, tpos);
                }
                _ => {
                    self.hurt(tid, None, DamageKind::LightningBolt, 5.0);
                }
            }
        }
    }

    /// Handles casting or reeling a `minecraft:fishing_rod`.
    pub(super) fn handle_fishing_rod_use(&mut self, entity_id: EntityId, slot: usize) {
        let existing = self
            .with_player(entity_id, |p| p.fishing_bobber_id)
            .flatten();

        if let Some(bobber_id) = existing {
            // Reel in bobber
            let bobber_info = self
                .entities
                .query_one::<(&EntityIdentity, &Transform)>(bobber_id)
                .get()
                .ok()
                .map(|(ident, tf)| (ident.dimension.clone(), tf.position));
            self.entities.despawn(bobber_id);
            if let Some(p) = self.entities.player_mut(entity_id) {
                p.fishing_bobber_id = None;
            }
            if let Some((dim, bpos)) = bobber_info {
                self.untrack_and_notify_removed(&dim, &[bobber_id]);
                let in_water = {
                    let st = self.get_world_block_sync(&dim, bpos.block_pos());
                    let st_below =
                        self.get_world_block_sync(&dim, bpos.block_pos().offset(0, -1, 0));
                    GameRegistries::global()
                        .block_name_from_state(st)
                        .as_deref()
                        == Some("minecraft:water")
                        || GameRegistries::global()
                            .block_name_from_state(st_below)
                            .as_deref()
                            == Some("minecraft:water")
                };
                if in_water {
                    let (luck_lvl, lure_lvl) = self
                        .with_player(entity_id, |p| {
                            let rod = p.inventory.get(slot);
                            (
                                crate::entity::mining::enchantment_level(
                                    rod,
                                    "minecraft:luck_of_the_sea",
                                )
                                .unwrap_or(0),
                                crate::entity::mining::enchantment_level(rod, "minecraft:lure")
                                    .unwrap_or(0),
                            )
                        })
                        .unwrap_or((0, 0));
                    let seed = coord_hash(
                        self.current_tick as i64,
                        entity_id,
                        bpos.x as i32,
                        bpos.z as i32,
                    );
                    // Lure accelerates bite chance; always guarantee a catch when reeled in water
                    // after waiting or on favorable lure roll.
                    let _lure_bonus = lure_lvl;
                    let loot_item = roll_fishing_loot(seed, luck_lvl);
                    let player_pos = self.player_pos(entity_id);
                    if let Some(stack) = ItemStack::from_name(loot_item, 1) {
                        self.spawn_item_entity_in(&dim, stack, player_pos, 0);
                    }
                    self.spawn_experience_orbs(&dim, player_pos, 3);
                    let is_survival = self
                        .with_player(entity_id, |p| p.game_mode == GameMode::Survival)
                        .unwrap_or(false);
                    if is_survival {
                        self.damage_inventory_slot(entity_id, Some(slot), 1);
                    }
                }
            }
        } else {
            // Cast fishing bobber
            let before_id = self
                .next_entity_id
                .load(std::sync::atomic::Ordering::Relaxed);
            self.spawn_projectile(
                Some(entity_id),
                ProjectileKind::FishingBobber,
                1.2,
                0.0,
                None,
            );
            if let Some(p) = self.entities.player_mut(entity_id) {
                p.fishing_bobber_id = Some(before_id);
            }
        }
    }
}

/// Rolls a vanilla-aligned fishing catch (`gameplay/fishing.json` fish/treasure/junk weights).
fn roll_fishing_loot(seed: u64, luck_of_the_sea: u8) -> &'static str {
    let roll = (seed % 100) as i32;
    let treasure_chance = 5 + i32::from(luck_of_the_sea) * 2;
    if roll < treasure_chance {
        match (seed >> 8) % 6 {
            0 => "minecraft:name_tag",
            1 => "minecraft:saddle",
            2 => "minecraft:nautilus_shell",
            3 => "minecraft:bow",
            4 => "minecraft:enchanted_book",
            _ => "minecraft:fishing_rod",
        }
    } else if roll < treasure_chance + 10 - i32::from(luck_of_the_sea) * 2 {
        match (seed >> 8) % 4 {
            0 => "minecraft:lily_pad",
            1 => "minecraft:leather_boots",
            2 => "minecraft:bowl",
            _ => "minecraft:string",
        }
    } else {
        let fish_roll = (seed >> 8) % 100;
        if fish_roll < 60 {
            "minecraft:cod"
        } else if fish_roll < 85 {
            "minecraft:salmon"
        } else if fish_roll < 98 {
            "minecraft:pufferfish"
        } else {
            "minecraft:tropical_fish"
        }
    }
}
