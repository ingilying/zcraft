//! Ender Dragon boss fight lifecycle, End Crystal destruction, `BossEvent` bar sync,
//! and exit portal activation (`minecraft:end_portal` + `minecraft:dragon_egg`) in `ServerLevel`.

use std::collections::HashSet;
use std::sync::atomic::Ordering;

use uuid::Uuid;

use crate::core::{BlockPos, GameRegistries, Identifier, Vec3};
use crate::entity::{
    DragonPhase, EndCrystalState, EntityId, EntityIdentity, GameMode, LivingStats, PlayerState,
    Transform,
};
use crate::protocol::entity_data::{DATA_DRAGON_PHASE, EntityDataValue, encode_set_entity_data};
use crate::protocol::packets::{
    encode_add_entity, encode_boss_event_add, encode_boss_event_progress, encode_boss_event_remove,
    encode_entity_position_sync, encode_remove_entities, ids,
};
use crate::world::DIM_THE_END;
use crate::world::nether_end_gen::end_pillar_specs;

use super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    /// Initializes the Ender Dragon and 10 pillar End Crystals when a player enters `the_end`
    /// and `level_data.dragon_killed == false`.
    pub fn ensure_dragon_fight_started(&mut self) {
        if self.level_data.dragon_killed || self.dragon_fight.active {
            return;
        }
        let regs = GameRegistries::global();
        let dragon_type_id = Identifier::parse("minecraft:ender_dragon")
            .ok()
            .and_then(|id| regs.entity_types.id_of(&id))
            .unwrap_or(0) as i32;
        let crystal_type_id = Identifier::parse("minecraft:end_crystal")
            .ok()
            .and_then(|id| regs.entity_types.id_of(&id))
            .unwrap_or(0) as i32;

        let dragon_id = self.next_entity_id.fetch_add(9, Ordering::Relaxed);
        self.dragon_fight.dragon_entity_id = Some(dragon_id);
        self.dragon_fight.active = true;
        self.dragon_fight.health = crate::entity::ENDER_DRAGON_MAX_HEALTH;
        self.dragon_fight.phase = DragonPhase::HoldingPattern;
        self.dragon_fight.crystals.clear();

        self.broadcast_in_dimension(
            DIM_THE_END,
            OutboundPacket::new(
                ids::PLAY_CB_ADD_ENTITY,
                encode_add_entity(
                    dragon_id,
                    Uuid::new_v4(),
                    dragon_type_id,
                    self.dragon_fight.pos,
                    0.0,
                    0.0,
                ),
            ),
        );
        if let Ok(meta) = encode_set_entity_data(
            dragon_id,
            &[(
                DATA_DRAGON_PHASE,
                EntityDataValue::VarInt(self.dragon_fight.phase as i32),
            )],
        ) {
            self.broadcast_in_dimension(
                DIM_THE_END,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, meta),
            );
        }

        let pillars = end_pillar_specs(self.level_data.seed);
        for &(px, pz, _, top_y) in &pillars {
            let cid = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
            let cpos = Vec3::new(
                f64::from(px) + 0.5,
                f64::from(top_y + 1),
                f64::from(pz) + 0.5,
            );
            self.dragon_fight.crystals.push(EndCrystalState {
                entity_id: cid,
                pos: cpos,
                alive: true,
            });
            self.broadcast_in_dimension(
                DIM_THE_END,
                OutboundPacket::new(
                    ids::PLAY_CB_ADD_ENTITY,
                    encode_add_entity(cid, Uuid::new_v4(), crystal_type_id, cpos, 0.0, 0.0),
                ),
            );
        }
    }

    /// Ticks the Ender Dragon fight: starts fight when players are in `the_end`, syncs
    /// `ClientboundBossEventPacket` (`id = 9`), advances flight/perch phases, and syncs position.
    pub(super) async fn tick_dragon_fight(&mut self) {
        let end_players: Vec<(EntityId, Vec3)> = self
            .entities
            .query::<hecs::With<(&EntityIdentity, &Transform, &LivingStats), &PlayerState>>()
            .iter()
            .filter(|(ident, _, living)| ident.dimension == DIM_THE_END && !living.dead)
            .map(|(ident, tf, _)| (ident.id, tf.position))
            .collect();

        let end_player_set: HashSet<EntityId> = end_players.iter().map(|(id, _)| *id).collect();

        // Remove boss bar from players who left `the_end`
        let departed: Vec<EntityId> = self
            .dragon_fight
            .viewers
            .iter()
            .copied()
            .filter(|id| !end_player_set.contains(id))
            .collect();
        for pid in departed {
            self.dragon_fight.viewers.remove(&pid);
            self.send_to(
                pid,
                OutboundPacket::new(
                    ids::PLAY_CB_BOSS_EVENT,
                    encode_boss_event_remove(self.dragon_fight.boss_bar_id),
                ),
            );
        }

        if end_players.is_empty() || self.level_data.dragon_killed {
            return;
        }

        self.ensure_dragon_fight_started();

        // Send BossEvent(Add) to newly arrived players in `the_end`
        for &(pid, _) in &end_players {
            if self.dragon_fight.viewers.insert(pid) {
                self.send_to(
                    pid,
                    OutboundPacket::new(
                        ids::PLAY_CB_BOSS_EVENT,
                        encode_boss_event_add(
                            self.dragon_fight.boss_bar_id,
                            "Ender Dragon",
                            self.dragon_fight.progress(),
                            0, // Pink
                            0, // Progress
                            0,
                        ),
                    ),
                );
            }
        }

        let nearest = end_players
            .iter()
            .filter(|&&(id, _)| {
                self.with_player(id, |p| {
                    matches!(p.game_mode, GameMode::Survival | GameMode::Adventure)
                })
                .unwrap_or(false)
            })
            .map(|(_, pos)| *pos)
            .next();

        let prev_phase = self.dragon_fight.phase;
        let (new_pos, yaw, healed) = self.dragon_fight.tick_step(nearest);
        if let Some(dragon_id) = self.dragon_fight.dragon_entity_id {
            self.broadcast_in_dimension(
                DIM_THE_END,
                OutboundPacket::new(
                    ids::PLAY_CB_ENTITY_POSITION_SYNC,
                    encode_entity_position_sync(dragon_id, new_pos, yaw, 0.0, false),
                ),
            );
            if self.dragon_fight.phase != prev_phase
                && let Ok(meta) = encode_set_entity_data(
                    dragon_id,
                    &[(
                        DATA_DRAGON_PHASE,
                        EntityDataValue::VarInt(self.dragon_fight.phase as i32),
                    )],
                )
            {
                self.broadcast_in_dimension(
                    DIM_THE_END,
                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, meta),
                );
            }
        }
        if healed {
            let pkt = OutboundPacket::new(
                ids::PLAY_CB_BOSS_EVENT,
                encode_boss_event_progress(
                    self.dragon_fight.boss_bar_id,
                    self.dragon_fight.progress(),
                ),
            );
            for &pid in &self.dragon_fight.viewers {
                self.send_to(pid, pkt.clone());
            }
        }
    }

    /// Sends `AddEntity` (and current `DATA_DRAGON_PHASE`) for the active Ender Dragon and all
    /// alive End Crystals to a player who just joined or teleported into `minecraft:the_end`.
    pub(super) fn sync_dragon_fight_to_player(&self, player_id: EntityId) {
        if !self.dragon_fight.active || self.level_data.dragon_killed {
            return;
        }
        let regs = GameRegistries::global();
        let dragon_type_id = Identifier::parse("minecraft:ender_dragon")
            .ok()
            .and_then(|id| regs.entity_types.id_of(&id))
            .unwrap_or(0) as i32;
        let crystal_type_id = Identifier::parse("minecraft:end_crystal")
            .ok()
            .and_then(|id| regs.entity_types.id_of(&id))
            .unwrap_or(0) as i32;

        if let Some(dragon_id) = self.dragon_fight.dragon_entity_id {
            self.send_to(
                player_id,
                OutboundPacket::new(
                    ids::PLAY_CB_ADD_ENTITY,
                    encode_add_entity(
                        dragon_id,
                        Uuid::new_v4(),
                        dragon_type_id,
                        self.dragon_fight.pos,
                        0.0,
                        0.0,
                    ),
                ),
            );
            if let Ok(meta) = encode_set_entity_data(
                dragon_id,
                &[(
                    DATA_DRAGON_PHASE,
                    EntityDataValue::VarInt(self.dragon_fight.phase as i32),
                )],
            ) {
                self.send_to(
                    player_id,
                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, meta),
                );
            }
        }
        for c in &self.dragon_fight.crystals {
            if c.alive {
                self.send_to(
                    player_id,
                    OutboundPacket::new(
                        ids::PLAY_CB_ADD_ENTITY,
                        encode_add_entity(
                            c.entity_id,
                            Uuid::new_v4(),
                            crystal_type_id,
                            c.pos,
                            0.0,
                            0.0,
                        ),
                    ),
                );
            }
        }
    }

    /// Destroys an End Crystal by `crystal_id`, triggers crystal explosion, and inflicts `10.0`
    /// backlash damage if the dragon was actively healing from it.
    pub async fn destroy_end_crystal(&mut self, crystal_id: EntityId) -> bool {
        let Some((cpos, was_healing)) = self.dragon_fight.destroy_crystal(crystal_id) else {
            return false;
        };
        self.broadcast_in_dimension(
            DIM_THE_END,
            OutboundPacket::new(
                ids::PLAY_CB_REMOVE_ENTITIES,
                encode_remove_entities(&[crystal_id]),
            ),
        );
        self.trigger_explosion(DIM_THE_END, None, cpos, 6.0, false)
            .await;
        if was_healing {
            self.damage_ender_dragon(None, 10.0, false).await;
        }
        true
    }

    /// Applies damage to the Ender Dragon (immune to projectiles while sitting on the fountain).
    /// When health reaches `0`, marks `dragon_killed = true`, removes the boss bar, activates the
    /// exit `minecraft:end_portal` at `(0, 63, 0)`, places `minecraft:dragon_egg` at `(0, 67, 0)`,
    /// and awards victory XP to players in `minecraft:the_end`.
    pub async fn damage_ender_dragon(
        &mut self,
        _attacker: Option<EntityId>,
        amount: f32,
        is_projectile: bool,
    ) -> bool {
        if !self.dragon_fight.active || self.level_data.dragon_killed || amount <= 0.0 {
            return false;
        }
        if is_projectile && self.dragon_fight.phase.is_sitting() {
            return false;
        }
        self.dragon_fight.health = (self.dragon_fight.health - amount).max(0.0);

        if self.dragon_fight.health > 0.0 {
            let pkt = OutboundPacket::new(
                ids::PLAY_CB_BOSS_EVENT,
                encode_boss_event_progress(
                    self.dragon_fight.boss_bar_id,
                    self.dragon_fight.progress(),
                ),
            );
            for &pid in &self.dragon_fight.viewers {
                self.send_to(pid, pkt.clone());
            }
            return true;
        }

        // Dragon defeated!
        self.level_data.dragon_killed = true;
        self.dragon_killed.store(true, Ordering::Release);
        self.dragon_fight.active = false;
        self.dragon_fight.phase = DragonPhase::Dying;
        if let Some(dragon_id) = self.dragon_fight.dragon_entity_id.take() {
            self.broadcast_in_dimension(
                DIM_THE_END,
                OutboundPacket::new(
                    ids::PLAY_CB_REMOVE_ENTITIES,
                    encode_remove_entities(&[dragon_id]),
                ),
            );
        }
        let remove_bar = OutboundPacket::new(
            ids::PLAY_CB_BOSS_EVENT,
            encode_boss_event_remove(self.dragon_fight.boss_bar_id),
        );
        let drained_viewers: Vec<EntityId> = self.dragon_fight.viewers.drain().collect();
        for pid in drained_viewers {
            self.send_to(pid, remove_bar.clone());
        }

        // Activate central exit portal ring (`minecraft:end_portal`) + place `minecraft:dragon_egg`
        let regs = GameRegistries::global();
        let end_portal = regs.block_state_id("minecraft:end_portal").unwrap_or(0);
        let dragon_egg = regs.block_state_id("minecraft:dragon_egg").unwrap_or(0);
        if end_portal != 0 {
            for dx in -2..=2 {
                for dz in -2..=2 {
                    let d2 = dx * dx + dz * dz;
                    if (1..=4).contains(&d2) {
                        for y in 64..=65 {
                            self.set_world_block_in(DIM_THE_END, BlockPos::new(dx, y, dz), 0)
                                .await;
                        }
                        self.set_world_block_in(DIM_THE_END, BlockPos::new(dx, 63, dz), end_portal)
                            .await;
                    }
                }
            }
        }
        if dragon_egg != 0 {
            self.set_world_block_in(DIM_THE_END, BlockPos::new(0, 67, 0), dragon_egg)
                .await;
        }

        // Grant victory XP to all players in `minecraft:the_end`
        let winners: Vec<EntityId> = self
            .entities
            .query::<hecs::With<&EntityIdentity, &PlayerState>>()
            .iter()
            .filter(|ident| ident.dimension == DIM_THE_END)
            .map(|ident| ident.id)
            .collect();
        for pid in winners {
            self.add_xp(pid, 12_000);
        }
        true
    }
}
