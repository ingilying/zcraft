//! Real `ExperienceOrb` entities (MC 26.3 `AddEntity (1)` with `minecraft:experience_orb`),
//! magnetic player attraction, and `minecraft:mending` durability repair (Phase 8 Step 10).

use std::collections::HashMap;

use uuid::Uuid;

use crate::core::{BlockPos, GameRegistries, Identifier, Vec3};
use crate::entity::physics::{
    CollisionContext, Liquid, eyes_in_water, fluid_cell, ground_friction, resolve_block_movement,
};
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, EntityKind, ExperienceOrbBundle,
    ExperienceOrbData, GameMode, LivingStats, OFFHAND_SLOT, PlayerState, Transform, Velocity,
};
use crate::protocol::packets::{encode_take_item_entity, ids};

use super::{OutboundPacket, ServerLevel};

const XP_SPLITS: &[i32] = &[2477, 1237, 617, 307, 149, 73, 37, 17, 7, 3, 1];
const XP_ORB_ATTRACT_RANGE_SQ: f64 = 64.0; // 8.0 blocks
const XP_ORB_PICKUP_RANGE_SQ: f64 = 2.25; // 1.5 blocks
const XP_ORB_DESPAWN_TICKS: u32 = 6000;
const XP_ORB_GRAVITY: f64 = 0.03;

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
            self.track_spawned_entity(dim, eid);
            spawned.push(eid);
        }
        spawned
    }

    /// Ticks all active `ExperienceOrb` entities: gravity, magnetic pull toward players within
    /// 8 blocks, pickup with `minecraft:mending` repair, and 5-minute despawn.
    pub(super) fn tick_experience_orbs(&mut self) {
        let mut players = super::systems::PlayerGroups::<Vec<(EntityId, Vec3, f64)>>::default();
        for (ident, tf, _, p) in self
            .entities
            .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
            .iter()
            .filter(|(_, _, living, p)| p.game_mode != GameMode::Spectator && !living.dead)
        {
            players
                .group_mut(&ident.dimension)
                .push((ident.id, tf.position, p.eye_height()));
        }

        let mut despawned: Vec<(EntityId, String)> = Vec::new();
        let mut pickups: Vec<(EntityId, EntityId, String, i32)> = Vec::new();

        {
            let dimensions = &self.dimensions;
            let fallback_chunks = &self.chunks;
            let mut chunk_cache = super::world_sim::DimChunkCache::new(dimensions, fallback_chunks);
            let (world, cmd, pending_despawns) = self.entities.split_mut();

            for (handle, (ident, tf, velocity, col, orb)) in world.query_mut::<(
                hecs::Entity,
                (
                    &EntityIdentity,
                    &mut Transform,
                    &mut Velocity,
                    &Collider,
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
                    .get(dim)
                    .into_iter()
                    .flatten()
                    .map(|(pid, ppos, eye_height)| {
                        (*pid, *ppos, *eye_height, ppos.distance_squared(pos))
                    })
                    .filter(|(_, _, _, d2)| *d2 <= XP_ORB_ATTRACT_RANGE_SQ)
                    .min_by(|a, b| a.3.total_cmp(&b.3));

                let following = if let Some((pid, ppos, eye_height, d2)) = nearest {
                    if orb.pickup_delay == 0 && d2 <= XP_ORB_PICKUP_RANGE_SQ {
                        cmd.despawn(handle);
                        pending_despawns.push(ident.id);
                        pickups.push((ident.id, pid, dim.clone(), orb.value));
                        continue;
                    }
                    Some((ppos, eye_height))
                } else {
                    None
                };

                let cache = chunk_cache.for_dim(dim);
                let body = col.bounding_box(pos);
                let colliding =
                    CollisionContext::default().intersects_blocks(body, |p| cache.get_block(p));
                let eye_y = pos.y + col.height * 0.85;
                let eye_bp = BlockPos::new(
                    pos.x.floor() as i32,
                    eye_y.floor() as i32,
                    pos.z.floor() as i32,
                );
                let eye_state = cache.get_block(eye_bp);
                let eye_in_water = fluid_cell(eye_state).is_some_and(|c| c.kind == Liquid::Water)
                    && eyes_in_water(eye_y, eye_bp, eye_state, || {
                        cache.get_block(eye_bp.offset(0, 1, 0))
                    });
                if eye_in_water {
                    vel.x *= f64::from(0.99_f32);
                    vel.y = (vel.y + f64::from(0.0005_f32)).min(f64::from(0.06_f32));
                    vel.z *= f64::from(0.99_f32);
                } else if !colliding {
                    vel.y -= XP_ORB_GRAVITY;
                }
                if GameRegistries::global()
                    .block_name_static_from_state(cache.get_block(pos.block_pos()))
                    == Some("minecraft:lava")
                {
                    vel = Vec3::new(0.0, 0.2, 0.0);
                }

                if let Some((ppos, eye_height)) = following {
                    let dx = ppos.x - pos.x;
                    let dy = ppos.y + eye_height / 2.0 - pos.y;
                    let dz = ppos.z - pos.z;
                    let length_sq = dx * dx + dy * dy + dz * dz;
                    if length_sq > 0.0 {
                        let length = length_sq.sqrt();
                        let power = 1.0 - length / 8.0;
                        let scale = power * power * 0.1 / length;
                        vel.x += dx * scale;
                        vel.y += dy * scale;
                        vel.z += dz * scale;
                    }
                }

                let fall_speed = vel.y;
                let res = resolve_block_movement(body, vel, 0., false, |p| cache.get_block(p));
                let final_pos = Vec3::new(
                    pos.x + res.delta.x,
                    pos.y + res.delta.y,
                    pos.z + res.delta.z,
                );
                let want_x = vel.x;
                let want_z = vel.z;
                if res.horizontal_collision {
                    if (res.delta.x - want_x).abs() > 1e-9 {
                        vel.x = 0.0;
                    }
                    if (res.delta.z - want_z).abs() > 1e-9 {
                        vel.z = 0.0;
                    }
                }
                if res.vertical_collision {
                    vel.y = 0.0;
                }
                let mut friction = f64::from(0.98_f32);
                if res.on_ground {
                    let below = cache.get_block(
                        Vec3::new(final_pos.x, final_pos.y - 0.000001, final_pos.z).block_pos(),
                    );
                    friction *= ground_friction(below);
                }
                vel = Vec3::new(vel.x * friction, vel.y * friction, vel.z * friction);
                if res.vertical_collision && res.delta.y < 0.0 && fall_speed < -XP_ORB_GRAVITY {
                    vel.y = -fall_speed * 0.4;
                }
                super::systems::movement::apply_flow(
                    col.bounding_box(final_pos),
                    &mut vel,
                    dim == crate::world::DIM_THE_NETHER,
                    false,
                    |p| cache.get_block(p),
                );

                if final_pos.distance_squared(pos) > 1e-10 || tf.on_ground != res.on_ground {
                    tf.position = final_pos;
                    tf.on_ground = res.on_ground;
                    tf.dirty = true;
                }
                velocity.0 = vel;
                orb.age_ticks += 1;
                orb.pickup_delay = orb.pickup_delay.saturating_sub(1);
            }
        }
        self.entities.flush_commands();

        let mut removed_by_dim: HashMap<String, Vec<EntityId>> = HashMap::new();
        for (eid, dim) in despawned {
            removed_by_dim.entry(dim).or_default().push(eid);
        }

        for (eid, pid, dim, xp_value) in pickups {
            removed_by_dim.entry(dim.clone()).or_default().push(eid);
            let remaining_xp = self.apply_mending_repair(pid, xp_value);
            if remaining_xp > 0 {
                self.add_xp(pid, remaining_xp);
            }
            self.broadcast_to_observers(
                &dim,
                pid,
                true,
                OutboundPacket::new(
                    ids::PLAY_CB_TAKE_ITEM_ENTITY,
                    encode_take_item_entity(eid, pid, 1),
                ),
            );
        }

        for (dim, ids_to_remove) in removed_by_dim {
            self.untrack_and_notify_removed(&dim, &ids_to_remove);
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
