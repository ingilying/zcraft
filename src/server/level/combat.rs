//! Combat, unified damage (`hurt`), knockback, death, and respawn handlers for `ServerLevel`.

use crate::api::{DamageKind, EntityDamageEvent, PlayerDeathEvent, PlayerRespawnEvent};
use crate::core::{GameRegistries, Identifier, Vec3};
use crate::entity::{EntityId, GameMode, knockback_velocity};
use crate::protocol::packets::{
    ClientboundPlayerPositionPacket, encode_remove_entities, encode_respawn,
    encode_set_entity_motion, encode_set_health, ids,
};
use crate::world::noise::coord_hash;

use super::{OutboundPacket, SPAWN_POS, ServerLevel};

impl ServerLevel {
    pub(super) fn handle_player_attack(&mut self, attacker_id: EntityId, target_id: EntityId) {
        if attacker_id == target_id {
            return;
        }
        let (Some((attacker_dim, attacker_pos)), Some((target_dim, target_pos))) = (
            self.entities
                .get(&attacker_id)
                .map(|e| (e.dimension.as_str(), e.transform.position)),
            self.entities
                .get(&target_id)
                .map(|e| (e.dimension.as_str(), e.transform.position)),
        ) else {
            return;
        };
        if attacker_dim != target_dim || attacker_pos.distance_squared(target_pos) > 36.0 {
            return;
        }
        self.hurt(target_id, Some(attacker_id), DamageKind::Melee, 1.0);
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
            living.health = (living.health - ev.amount).max(0.0);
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
                self.entities.remove(&victim_id);
                self.broadcast(OutboundPacket::new(
                    ids::PLAY_CB_REMOVE_ENTITIES,
                    encode_remove_entities(&[victim_id]),
                ));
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
                        self.spawn_item_entity(stack, victim_pos, 10);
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
