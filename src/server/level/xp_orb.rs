//! Real `ExperienceOrb` entities (MC 26.3 `AddEntity (1)` with `minecraft:experience_orb`),
//! magnetic player attraction, and `minecraft:mending` durability repair (Phase 8 Step 10).

use uuid::Uuid;

use crate::core::{GameRegistries, GameplayTables, Identifier, Vec3};
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, EntityKind, ExperienceOrbBundle,
    ExperienceOrbData, GameMode, LivingStats, OFFHAND_SLOT, PlayerState, Transform, Velocity,
};
use crate::protocol::entity_data::{EntityDataValue, encode_set_entity_data};
use crate::protocol::packets::{encode_add_entity_full, encode_remove_entities, encode_sound, ids};

use super::{OutboundPacket, ServerLevel};

const XP_SPLITS: &[i32] = &[2477, 1237, 617, 307, 149, 73, 37, 17, 7, 3, 1];
const XP_ORB_ATTRACT_RANGE_SQ: f64 = 64.0; // 8.0 blocks
const XP_ORB_PICKUP_RANGE_SQ: f64 = 2.25; // 1.5 blocks
const XP_ORB_DESPAWN_TICKS: u32 = 6000;

impl ServerLevel {
    /// Splits `total_xp` into vanilla-sized `ExperienceOrb` entities and spawns them at `pos`.
    pub fn spawn_experience_orbs(
        &mut self,
        dim: &str,
        pos: Vec3,
        mut total_xp: i32,
    ) -> Vec<EntityId> {
        let mut spawned = Vec::new();
        if total_xp <= 0 {
            return spawned;
        }
        let regs = GameRegistries::global();
        let entity_type_id = Identifier::parse("minecraft:experience_orb")
            .ok()
            .and_then(|id| regs.entity_types.id_of(&id))
            .unwrap_or(0);

        while total_xp > 0 {
            let chunk = XP_SPLITS
                .iter()
                .copied()
                .find(|&s| s <= total_xp)
                .unwrap_or(1);
            total_xp -= chunk;

            let eid = self
                .next_entity_id
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let uuid = Uuid::new_v4();
            let vel = Vec3::new(0.0, 0.15, 0.0);
            self.entities.spawn_bundle(
                eid,
                uuid,
                ExperienceOrbBundle {
                    identity: EntityIdentity {
                        id: eid,
                        uuid,
                        entity_type_id,
                        kind: EntityKind::ExperienceOrb,
                        dimension: dim.to_owned(),
                    },
                    transform: Transform::new(pos, 0.0, 0.0, false),
                    velocity: Velocity(vel),
                    collider: Collider::new(0.25, 0.5),
                    activation: ActivationState::default(),
                    xp_orb: ExperienceOrbData {
                        value: chunk,
                        age_ticks: 0,
                        pickup_delay: 2,
                    },
                },
            );
            self.broadcast_in_dimension(
                dim,
                OutboundPacket::new(
                    ids::PLAY_CB_ADD_ENTITY,
                    encode_add_entity_full(
                        eid,
                        uuid,
                        entity_type_id as i32,
                        pos,
                        vel,
                        0.0,
                        0.0,
                        0.0,
                        chunk,
                    ),
                ),
            );
            // Sync XP value metadata (index 8 in MC 26.3 ExperienceOrb).
            if let Ok(body) = encode_set_entity_data(eid, &[(8, EntityDataValue::VarInt(chunk))]) {
                self.broadcast_in_dimension(
                    dim,
                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                );
            }
            spawned.push(eid);
        }
        spawned
    }

    /// Ticks all active `ExperienceOrb` entities: gravity, magnetic pull toward players within
    /// 8 blocks, pickup with `minecraft:mending` repair, and 5-minute despawn.
    pub(super) fn tick_experience_orbs(&mut self) {
        let players: Vec<(EntityId, String, Vec3)> = self
            .entities
            .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
            .iter()
            .filter(|(_, _, living, p)| p.game_mode != GameMode::Spectator && !living.dead)
            .map(|(ident, tf, _, _)| (ident.id, ident.dimension.clone(), tf.position))
            .collect();

        let mut despawned: Vec<(EntityId, String)> = Vec::new();
        let mut pickups: Vec<(EntityId, EntityId, String, Vec3, i32)> = Vec::new();

        {
            let dimensions = &self.dimensions;
            let fallback_chunks = &self.chunks;
            let mut chunk_cache = super::world_sim::DimChunkCache::new(dimensions, fallback_chunks);
            let (world, cmd, pending_despawns) = self.entities.split_mut();

            for (handle, (ident, tf, velocity, orb)) in world.query_mut::<(
                hecs::Entity,
                (
                    &EntityIdentity,
                    &mut Transform,
                    &mut Velocity,
                    &mut ExperienceOrbData,
                ),
            )>() {
                let dim = &ident.dimension;
                self.profile
                    .count(crate::server::level::TickPhase::Experience, 1);
                if orb.age_ticks >= XP_ORB_DESPAWN_TICKS {
                    cmd.despawn(handle);
                    pending_despawns.push(ident.id);
                    despawned.push((ident.id, dim.clone()));
                    continue;
                }

                let pos = tf.position;
                let mut vel = velocity.0;

                // Find nearest player within 8.0 blocks
                let nearest = players
                    .iter()
                    .filter(|(_, pdim, _)| pdim == dim)
                    .map(|(pid, _, ppos)| (*pid, *ppos, ppos.distance_squared(pos)))
                    .filter(|(_, _, d2)| *d2 <= XP_ORB_ATTRACT_RANGE_SQ)
                    .min_by(|a, b| a.2.total_cmp(&b.2));

                if let Some((pid, ppos, d2)) = nearest {
                    if orb.pickup_delay == 0 && d2 <= XP_ORB_PICKUP_RANGE_SQ {
                        cmd.despawn(handle);
                        pending_despawns.push(ident.id);
                        pickups.push((ident.id, pid, dim.clone(), ppos, orb.value));
                        continue;
                    }
                    let raw_dx = ppos.x - pos.x;
                    let raw_dy = ppos.y + 0.9 - pos.y;
                    let raw_dz = ppos.z - pos.z;
                    let pull_dist = (raw_dx * raw_dx + raw_dy * raw_dy + raw_dz * raw_dz)
                        .sqrt()
                        .max(0.1);
                    let strength = (1.0 - pull_dist / 8.0).clamp(0.0, 1.0);
                    vel.x =
                        (vel.x + (raw_dx / pull_dist) * strength * strength * 0.1).clamp(-0.5, 0.5);
                    vel.y =
                        (vel.y + (raw_dy / pull_dist) * strength * strength * 0.1).clamp(-0.5, 0.5);
                    vel.z =
                        (vel.z + (raw_dz / pull_dist) * strength * strength * 0.1).clamp(-0.5, 0.5);
                } else {
                    vel.y = (vel.y - 0.03) * 0.98;
                }

                let next_pos = Vec3::new(pos.x + vel.x, pos.y + vel.y, pos.z + vel.z);
                let below = chunk_cache.get_block(dim, next_pos.block_pos());
                let final_pos = if below != 0 && vel.y < 0.0 {
                    vel.y = 0.0;
                    Vec3::new(next_pos.x, pos.y, next_pos.z)
                } else {
                    next_pos
                };

                if final_pos.distance_squared(pos) > 1e-10 {
                    tf.position = final_pos;
                    tf.dirty = true;
                }
                velocity.0 = vel;
                orb.age_ticks += 1;
                orb.pickup_delay = orb.pickup_delay.saturating_sub(1);
            }
        }
        self.entities.flush_commands();

        for (eid, dim) in despawned {
            self.broadcast_in_dimension(
                &dim,
                OutboundPacket::new(ids::PLAY_CB_REMOVE_ENTITIES, encode_remove_entities(&[eid])),
            );
        }

        for (eid, pid, dim, ppos, xp_value) in pickups {
            self.broadcast_in_dimension(
                &dim,
                OutboundPacket::new(ids::PLAY_CB_REMOVE_ENTITIES, encode_remove_entities(&[eid])),
            );
            let remaining_xp = self.apply_mending_repair(pid, xp_value);
            if remaining_xp > 0 {
                self.add_xp(pid, remaining_xp);
            }
            if let Some(sound_id) =
                GameplayTables::global().sound_event_id("minecraft:entity.experience_orb.pickup")
            {
                self.broadcast_in_dimension(
                    &dim,
                    OutboundPacket::new(
                        ids::PLAY_CB_SOUND,
                        encode_sound(sound_id, 0, ppos, 0.2, 1.0, self.current_tick as i64),
                    ),
                );
            }
        }
    }

    /// Repairs equipped/held items with `minecraft:mending` at `1 XP = 2 durability`,
    /// returning any leftover XP to add to the player's XP bar.
    fn apply_mending_repair(&mut self, player_id: EntityId, mut xp: i32) -> i32 {
        let mut repaired_any = false;
        if let Some(player) = self.entities.player_mut(player_id) {
            let candidates = [
                player.inventory.selected_slot_index(),
                OFFHAND_SLOT,
                5,
                6,
                7,
                8,
            ];
            for slot in candidates {
                if xp <= 0 {
                    break;
                }
                let stack = player.inventory.get(slot).clone();
                if stack.is_empty() {
                    continue;
                }
                let has_mending =
                    crate::entity::mining::enchantment_level(&stack, "minecraft:mending")
                        .is_some_and(|lvl| lvl > 0);
                let cur_damage = stack.components().damage.unwrap_or(0);
                if has_mending && cur_damage > 0 {
                    let repair_points = (xp * 2).min(cur_damage);
                    let xp_used = (repair_points + 1) / 2;
                    let mut updated = stack;
                    updated.components_mut().damage = Some((cur_damage - repair_points).max(0));
                    player.inventory.set(slot, updated);
                    xp -= xp_used;
                    repaired_any = true;
                }
            }
        }
        if repaired_any {
            self.sync_inventory(player_id);
            self.broadcast_player_equipment(player_id);
        }
        xp.max(0)
    }
}
