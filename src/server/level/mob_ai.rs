//! Mob spawning and A* chase/melee AI tick loop for `ServerLevel`.

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use crate::api::DamageKind;
use crate::core::Vec3;
use crate::entity::{Entity, EntityId, EntityKind, GameMode, MobKind, find_path};
use crate::protocol::packets::{encode_add_entity, ids};
use crate::world::DIM_OVERWORLD;

use super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    /// Spawns a passive or hostile mob and broadcasts `AddEntity` to all players.
    /// Returns `None` when the target chunk already reached `max_entities_per_chunk`.
    pub fn spawn_mob(&mut self, mob_kind: MobKind, position: Vec3) -> Option<EntityId> {
        if !self.can_spawn_at(DIM_OVERWORLD, position) {
            return None;
        }
        let id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
        let mob = Entity::new_mob(id, mob_kind, position);
        let add_pkt = OutboundPacket::new(
            ids::PLAY_CB_ADD_ENTITY,
            encode_add_entity(id, mob.uuid, mob.entity_type_id as i32, position, 0.0, 0.0),
        );
        self.entities.insert(id, mob);
        self.broadcast(add_pkt);
        Some(id)
    }

    /// Ticks mob AI: hostile mobs acquire nearby survival players, pathfind via A*,
    /// move along waypoints, and deal melee damage in range. Mobs outside their Entity
    /// Activation Range are skipped entirely.
    pub(super) async fn tick_mobs(&mut self) {
        let survival_players: Vec<(EntityId, Vec3)> = self
            .entities
            .values()
            .filter(|e| {
                e.player.as_ref().is_some_and(|p| {
                    matches!(p.game_mode, GameMode::Survival | GameMode::Adventure)
                }) && e.living.is_some_and(|l| !l.dead)
            })
            .map(|e| (e.id, e.transform.position))
            .collect();

        let mob_ids: Vec<EntityId> = self
            .entities
            .values()
            .filter(|e| e.kind == EntityKind::Mob && e.active)
            .map(|e| e.id)
            .collect();

        let mut melee_attacks = Vec::new();

        for mob_id in mob_ids {
            let (mob_kind, mob_pos, needs_repath) = {
                let Some(entity) = self.entities.get_mut(&mob_id) else {
                    continue;
                };
                let Some(mob) = entity.mob.as_mut() else {
                    continue;
                };
                mob.repath_cooldown = mob.repath_cooldown.saturating_sub(1);
                mob.attack_cooldown = mob.attack_cooldown.saturating_sub(1);
                (
                    mob.mob_kind,
                    entity.transform.position,
                    mob.repath_cooldown == 0 || mob.path_index >= mob.path.len(),
                )
            };

            if !mob_kind.is_hostile() {
                continue;
            }

            let nearest = survival_players
                .iter()
                .filter(|(_, p)| p.distance_squared(mob_pos) <= 256.0)
                .min_by(|(_, a), (_, b)| {
                    a.distance_squared(mob_pos)
                        .total_cmp(&b.distance_squared(mob_pos))
                })
                .copied();

            let Some((target_id, target_pos)) = nearest else {
                continue;
            };

            if mob_pos.distance_squared(target_pos) <= 2.25 {
                if let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                    && mob.attack_cooldown == 0
                {
                    mob.attack_cooldown = 20;
                    melee_attacks.push((mob_id, target_id, mob_kind.attack_damage()));
                }
                continue;
            }

            if needs_repath {
                let start_block = mob_pos.block_pos();
                let goal_block = target_pos.block_pos();
                let mut walkable_cache = HashMap::new();
                for dx in -8..=8 {
                    for dz in -8..=8 {
                        let p = start_block.offset(dx, 0, dz);
                        let feet = self.get_world_block(p).await;
                        let head = self.get_world_block(p.offset(0, 1, 0)).await;
                        let ground = self.get_world_block(p.offset(0, -1, 0)).await;
                        walkable_cache.insert(p, feet == 0 && head == 0 && ground != 0);
                    }
                }
                if let Some(path) = find_path(start_block, goal_block, 128, |p| {
                    walkable_cache.get(&p).copied().unwrap_or(false)
                }) && let Some(mob) = self.entities.get_mut(&mob_id).and_then(|e| e.mob.as_mut())
                {
                    mob.target_entity = Some(target_id);
                    mob.path = path;
                    mob.path_index = 0;
                    mob.repath_cooldown = 10;
                }
            }

            if let Some(entity) = self.entities.get_mut(&mob_id)
                && let Some(mob) = entity.mob.as_mut()
                && let Some(&wp) = mob.path.get(mob.path_index)
            {
                let wp_pos = Vec3::new(
                    f64::from(wp.x) + 0.5,
                    f64::from(wp.y),
                    f64::from(wp.z) + 0.5,
                );
                let dx = wp_pos.x - mob_pos.x;
                let dz = wp_pos.z - mob_pos.z;
                let dist = (dx * dx + dz * dz).sqrt();
                let speed = mob_kind.move_speed();
                let (next_pos, yaw) = if dist <= speed {
                    mob.path_index += 1;
                    (wp_pos, (-dx).atan2(dz).to_degrees() as f32)
                } else {
                    let next = Vec3::new(
                        mob_pos.x + dx / dist * speed,
                        wp_pos.y,
                        mob_pos.z + dz / dist * speed,
                    );
                    (next, (-dx).atan2(dz).to_degrees() as f32)
                };
                entity.set_transform(next_pos, Some(yaw), Some(0.0), true);
            }
        }

        for (mob_id, target_id, dmg) in melee_attacks {
            self.hurt(target_id, Some(mob_id), DamageKind::Melee, dmg);
        }
    }
}
