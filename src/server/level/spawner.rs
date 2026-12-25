//! Natural mob spawning cycle, category mob caps, light gates, and despawn sphere
//! (`net.minecraft.world.level.NaturalSpawner`) integrated into `ServerLevel`.

use std::collections::{HashMap, HashSet};

use crate::core::{BlockPos, ChunkPos, GameRegistries, Vec3};
use crate::entity::{
    EntityId, EntityIdentity, GameMode, LivingStats, MobCore, MobKind, PlayerState, Transform,
};
use crate::world::noise::Xoroshiro128PlusPlus;
use crate::world::{
    DIM_OVERWORLD, DespawnDecision, MobCategory, can_creature_spawn, can_monster_spawn,
    evaluate_despawn_sphere,
};

use super::ServerLevel;

const MIN_SPAWN_DIST_SQ: f64 = 24.0 * 24.0;
const MAX_SPAWN_DIST_SQ: f64 = 128.0 * 128.0;

impl ServerLevel {
    /// Ticks natural despawning (every tick) and natural mob spawning (monsters every 20 ticks,
    /// passive creatures every 400 ticks) across all active dimensions.
    pub(super) async fn tick_natural_spawning(&mut self) {
        self.tick_despawn_sphere();

        let do_monsters = self.natural_spawning_enabled && self.current_tick.is_multiple_of(20);
        let do_creatures = self.natural_spawning_enabled && self.current_tick.is_multiple_of(400);
        if !do_monsters && !do_creatures {
            return;
        }

        if do_monsters {
            self.run_natural_spawn_pass(MobCategory::Monster).await;
        }
        if do_creatures {
            self.run_natural_spawn_pass(MobCategory::Creature).await;
        }
    }

    /// Enforces vanilla despawn sphere (`> 128` immediate, `32..=128` random after 600 ticks).
    pub fn tick_despawn_sphere(&mut self) {
        let mut players_by_dim: HashMap<String, Vec<Vec3>> = HashMap::new();
        for (ident, tf, living, p) in self
            .entities
            .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
            .iter()
        {
            if matches!(p.game_mode, GameMode::Survival | GameMode::Adventure) && !living.dead {
                players_by_dim
                    .entry(ident.dimension.clone())
                    .or_default()
                    .push(tf.position);
            }
        }

        let mut rng =
            Xoroshiro128PlusPlus::from_seed(self.level_data.seed ^ (self.current_tick as i64));
        let mut to_despawn: Vec<(String, EntityId)> = Vec::new();

        for (ident, tf, mob) in self
            .entities
            .query_mut::<(&EntityIdentity, &Transform, &mut MobCore)>()
        {
            if mob.persistence_required {
                continue;
            }
            let Some(players) = players_by_dim.get(&ident.dimension) else {
                continue;
            };
            let min_dist_sq = players
                .iter()
                .map(|p| p.distance_squared(tf.position))
                .fold(f64::INFINITY, f64::min);

            if min_dist_sq <= 32.0 * 32.0 {
                mob.no_action_ticks = 0;
            } else {
                mob.no_action_ticks = mob.no_action_ticks.saturating_add(1);
            }

            let decision = evaluate_despawn_sphere(
                min_dist_sq,
                mob.no_action_ticks,
                mob.persistence_required,
                rng.next_u32_bounded(800),
            );
            if matches!(
                decision,
                DespawnDecision::DespawnImmediate | DespawnDecision::DespawnRandom
            ) {
                to_despawn.push((ident.dimension.clone(), ident.id));
            }
        }

        if !to_despawn.is_empty() {
            let mut by_dim: HashMap<String, Vec<EntityId>> = HashMap::new();
            for (dim, id) in to_despawn {
                self.entities.despawn(id);
                by_dim.entry(dim).or_default().push(id);
            }
            for (dim, ids_to_remove) in by_dim {
                self.untrack_and_notify_removed(&dim, &ids_to_remove);
            }
        }
    }

    /// Runs one natural spawning pass for `category` across every dimension with players.
    pub async fn run_natural_spawn_pass(&mut self, category: MobCategory) {
        let mut players_by_dim: HashMap<String, Vec<Vec3>> = HashMap::new();
        for (ident, tf, living) in self
            .entities
            .query::<hecs::With<(&EntityIdentity, &Transform, &LivingStats), &PlayerState>>()
            .iter()
        {
            if !living.dead {
                players_by_dim
                    .entry(ident.dimension.clone())
                    .or_default()
                    .push(tf.position);
            }
        }

        let mut rng = Xoroshiro128PlusPlus::from_seed(
            self.level_data.seed ^ ((self.current_tick as i64).wrapping_mul(0x9E37_79B9)),
        );
        let regs = GameRegistries::global();

        for (dim_id, player_positions) in players_by_dim {
            let Some(chunks) = self.dimensions.get(&dim_id).map(|d| d.chunks.clone()) else {
                continue;
            };

            // Eligible spawning chunks: loaded chunks within 8 chunks of any player
            let loaded_positions = chunks.loaded_positions().await;
            let mut eligible: Vec<ChunkPos> = Vec::new();
            let mut seen = HashSet::new();
            for cpos in loaded_positions {
                let near_player = player_positions.iter().any(|p| {
                    let pc = p.block_pos().chunk_pos();
                    (cpos.x - pc.x).abs() <= 8 && (cpos.z - pc.z).abs() <= 8
                });
                if near_player && seen.insert(cpos) {
                    eligible.push(cpos);
                }
            }
            if eligible.is_empty() {
                continue;
            }

            let cap = category.cap_for_chunks(eligible.len()).max(1);
            let current_count = self
                .entities
                .query::<(&EntityIdentity, &MobCore)>()
                .iter()
                .filter(|(ident, m)| ident.dimension == dim_id && m.mob_kind.category() == category)
                .count();
            if current_count >= cap {
                continue;
            }

            // Try up to 4 candidate chunks per pass
            let attempts = eligible.len().min(4);
            let mut spawned_this_pass = 0usize;
            for _ in 0..attempts {
                if current_count + spawned_this_pass >= cap {
                    break;
                }
                let cpos = eligible[rng.next_u32_bounded(eligible.len() as u32) as usize];
                let Ok(handle) = chunks.get_or_load_chunk(cpos).await else {
                    continue;
                };
                let lx = rng.next_u32_bounded(16) as usize;
                let lz = rng.next_u32_bounded(16) as usize;

                // Find candidate spawn Y + light levels + biome + structures under read lock
                let (
                    wpos,
                    below_state,
                    block_light,
                    sky_light,
                    biome_id,
                    mut active_structs,
                    ref_anchors,
                ) = {
                    let chunk = handle.read().expect("chunk lock poisoned");
                    let min_y = chunk.min_y();
                    let max_y = chunk.max_y();
                    let light_table = crate::world::BlockLightTable::global();
                    let mut candidates: Vec<(i32, u32)> = Vec::new();
                    for y in (min_y + 1..max_y - 2).rev() {
                        let feet = chunk.get_block(lx, y, lz);
                        let head = chunk.get_block(lx, y + 1, lz);
                        let below = chunk.get_block(lx, y - 1, lz);
                        if feet == 0 && head == 0 && light_table.is_solid(below) {
                            candidates.push((y, below));
                            if category == MobCategory::Creature {
                                break;
                            }
                        }
                    }
                    if candidates.is_empty() {
                        continue;
                    }
                    let (y, below_state) = if category == MobCategory::Monster {
                        candidates[rng.next_u32_bounded(candidates.len() as u32) as usize]
                    } else {
                        candidates[0]
                    };
                    let sec_idx = ((y - min_y) >> 4) as usize;
                    let local_y = ((y - min_y) & 15) as usize;
                    let block_light = chunk
                        .block_light()
                        .and_then(|l| l.get(sec_idx))
                        .map_or(0, |layer| layer.get(lx, local_y, lz));
                    let sky_light = if chunk.has_skylight() {
                        chunk
                            .sky_light()
                            .and_then(|l| l.get(sec_idx))
                            .map_or(15, |layer| layer.get(lx, local_y, lz))
                    } else {
                        0
                    };
                    let biome_id =
                        chunk.sections()[sec_idx].get_biome(lx >> 2, local_y >> 2, lz >> 2);
                    let wpos = BlockPos::new(cpos.x * 16 + lx as i32, y, cpos.z * 16 + lz as i32);
                    let active_structs: Vec<String> = chunk
                        .active_structures_at(wpos)
                        .into_iter()
                        .map(ToOwned::to_owned)
                        .collect();
                    let mut ref_anchors: Vec<(String, ChunkPos)> = Vec::new();
                    for (struct_id, anchor_list) in chunk.structure_references() {
                        for &anchor in anchor_list {
                            if anchor != cpos {
                                ref_anchors.push((struct_id.clone(), anchor));
                            }
                        }
                    }
                    (
                        wpos,
                        below_state,
                        block_light,
                        sky_light,
                        biome_id,
                        active_structs,
                        ref_anchors,
                    )
                };

                // Resolve cross-chunk structure_references pointing to already-loaded anchor chunks
                for (struct_id, anchor_pos) in ref_anchors {
                    if active_structs.contains(&struct_id) {
                        continue;
                    }
                    if let Some(anchor_handle) = chunks.get_loaded_sync(anchor_pos) {
                        let anchor_chunk = anchor_handle.read().expect("chunk lock poisoned");
                        if anchor_chunk
                            .structure_starts()
                            .get(&struct_id)
                            .is_some_and(|bb| bb.contains(wpos))
                        {
                            active_structs.push(struct_id);
                        }
                    }
                }
                let spawn_vec = Vec3::new(
                    f64::from(wpos.x) + 0.5,
                    f64::from(wpos.y),
                    f64::from(wpos.z) + 0.5,
                );

                // Player distance gate: 24 <= d <= 128
                let nearest_sq = player_positions
                    .iter()
                    .map(|p| p.distance_squared(spawn_vec))
                    .fold(f64::INFINITY, f64::min);
                if !(MIN_SPAWN_DIST_SQ..=MAX_SPAWN_DIST_SQ).contains(&nearest_sq) {
                    continue;
                }

                // Light & surface gate
                let is_overworld = dim_id == DIM_OVERWORLD;
                let light_ok = match category {
                    MobCategory::Monster => {
                        can_monster_spawn(block_light, sky_light, self.day_time, is_overworld)
                    }
                    MobCategory::Creature => {
                        let ground_name =
                            regs.block_name_from_state(below_state).unwrap_or_default();
                        can_creature_spawn(&ground_name, sky_light)
                    }
                    _ => true,
                };
                if !light_ok {
                    continue;
                }

                let struct_refs: Vec<&str> = active_structs.iter().map(String::as_str).collect();
                let Some(entry) =
                    self.spawn_table
                        .pick_spawn(biome_id, &struct_refs, category, &mut rng)
                else {
                    continue;
                };
                let Some(kind) = MobKind::from_name(&entry.entity_type) else {
                    continue;
                };
                let count_span = entry.max_count.saturating_sub(entry.min_count) + 1;
                let group_size = (entry.min_count + rng.next_u32_bounded(count_span))
                    .min((cap - current_count - spawned_this_pass) as u32);
                for _ in 0..group_size {
                    if self.spawn_mob_in(&dim_id, kind, spawn_vec).is_some() {
                        spawned_this_pass += 1;
                    }
                }
            }
        }
    }
}
