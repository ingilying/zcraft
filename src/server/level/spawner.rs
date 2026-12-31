//! Natural mob spawning cycle, category mob caps, light gates, and despawn sphere
//! (`net.minecraft.world.level.NaturalSpawner`) integrated into `ServerLevel`.

use std::collections::HashMap;

use crate::core::{Aabb, BlockPos, ChunkPos, GameRegistries, TagRegistry, Vec3};
use crate::entity::{
    Collider, EntityId, EntityIdentity, GameMode, LivingStats, MobCore, MobKind, PlayerState,
    Transform,
};
use crate::world::noise::Xoroshiro128PlusPlus;
use crate::world::{
    BlockCollisionTable, BlockLightTable, ChunkManager, DIM_OVERWORLD, DespawnDecision,
    MobCategory, can_creature_spawn, can_monster_spawn, effective_sky_light,
    evaluate_despawn_sphere, is_slime_chunk,
};

use super::{ServerLevel, SlimeSpawnConfig};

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

    fn spawning_players(&self) -> HashMap<String, Vec<Vec3>> {
        let mut players_by_dim: HashMap<String, Vec<Vec3>> = HashMap::new();
        for (ident, tf, living, p) in self
            .entities
            .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
            .iter()
        {
            if p.game_mode != GameMode::Spectator && !living.dead {
                players_by_dim
                    .entry(ident.dimension.clone())
                    .or_default()
                    .push(tf.position);
            }
        }

        players_by_dim
    }

    /// Enforces vanilla despawn sphere (`> 128` immediate, `32..=128` random after 600 ticks).
    pub fn tick_despawn_sphere(&mut self) {
        let players_by_dim = self.spawning_players();

        let mut rng =
            Xoroshiro128PlusPlus::from_seed(self.level_data.seed ^ (self.current_tick as i64));
        let mut to_despawn: Vec<(String, EntityId)> = Vec::new();

        for (ident, tf, mob, cure, villager, enderman, cat, tame, leash) in
            self.entities.query_mut::<(
                &EntityIdentity,
                &Transform,
                &mut MobCore,
                Option<&crate::entity::components::ZombieVillagerCuring>,
                Option<&crate::entity::VillagerState>,
                Option<&crate::entity::components::EndermanState>,
                Option<&mut crate::entity::components::FelineState>,
                Option<&crate::entity::Tameable>,
                Option<&crate::entity::Leashable>,
            )>()
        {
            if let Some(cat) = cat {
                cat.ticks = cat.ticks.saturating_add(1);
                if cat.ticks <= 2400
                    || cat.trusting
                    || tame.is_some_and(|t| t.owner_uuid.is_some())
                    || cat.custom_name.is_some()
                    || leash.is_some_and(|l| l.leashed_to.is_some())
                {
                    continue;
                }
            }
            let zv_protected = mob.mob_kind == MobKind::ZombieVillager
                && (cure.is_some_and(|c| c.is_converting()) || villager.is_some_and(|v| v.xp > 0));
            let em_protected = mob.mob_kind == MobKind::Enderman
                && enderman.is_some_and(|e| e.carried_block.is_some());
            if mob.persistence_required
                || matches!(mob.mob_kind, MobKind::Wolf | crate::entity::ai::PARROT)
                || zv_protected
                || em_protected
                || mob.mob_kind.entity_type_name() == "minecraft:ender_dragon"
            {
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
        let players_by_dim = self.spawning_players();

        let mut rng = Xoroshiro128PlusPlus::from_seed(
            self.level_data.seed ^ ((self.current_tick as i64).wrapping_mul(0x9E37_79B9)),
        );

        for (dim_id, player_positions) in players_by_dim {
            if category == MobCategory::Monster && self.level_data.difficulty == 0 {
                continue;
            }
            let Some(chunks) = self.dimensions.get(&dim_id).map(|d| d.chunks.clone()) else {
                continue;
            };

            // Eligible spawning chunks: loaded chunks within 8 chunks of any player
            let loaded_positions = chunks.loaded_positions().await;
            let mut eligible: Vec<ChunkPos> = Vec::new();
            for cpos in loaded_positions {
                let near_player = player_positions.iter().any(|p| {
                    let pc = p.block_pos().chunk_pos();
                    (cpos.x - pc.x).abs() <= 8 && (cpos.z - pc.z).abs() <= 8
                });
                if near_player {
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

            let area = SpawnArea {
                chunks: &chunks,
                players: &player_positions,
                category,
                day_time: self.day_time,
                world_spawn: (dim_id == DIM_OVERWORLD).then(|| self.overworld_spawn_pos()),
                is_overworld: dim_id == DIM_OVERWORLD,
                difficulty: self.level_data.difficulty,
                seed: self.level_data.seed,
                slime_spawn: self
                    .dimensions
                    .get(&dim_id)
                    .map_or_else(SlimeSpawnConfig::default, |d| d.runtime.slime_spawn),
            };
            let mut occupied: Vec<Aabb> = self
                .entities
                .query::<(&EntityIdentity, &Transform, &Collider, &LivingStats)>()
                .iter()
                .filter(|(id, _, _, living)| id.dimension == dim_id && !living.dead)
                .map(|(_, tf, col, _)| col.bounding_box(tf.position))
                .collect();
            let mut remaining = cap - current_count;
            // Sample distinct loaded chunks without replacement.
            for _ in 0..eligible.len().min(4) {
                if remaining == 0 {
                    break;
                }
                let index = rng.next_u32_bounded(eligible.len() as u32) as usize;
                let cpos = eligible.swap_remove(index);
                let Some(mut pos) = area.start(cpos, &mut rng) else {
                    continue;
                };
                let Some(site) = area.site(pos) else {
                    continue;
                };
                let refs: Vec<_> = site.structures.iter().map(String::as_str).collect();
                let Some(entry) = self
                    .spawn_table
                    .pick_spawn(site.biome, &refs, category, &mut rng)
                    .cloned()
                else {
                    continue;
                };
                let Some(kind) = MobKind::from_name(&entry.entity_type) else {
                    continue;
                };
                if !area.kind_spawn_allowed(kind, &site, pos, &mut rng) {
                    continue;
                }
                let (half_width, height) = kind.spawn_dimensions();
                let collider = Collider::new(half_width, height);
                let count_span = entry.max_count.saturating_sub(entry.min_count) + 1;
                let group_size =
                    (entry.min_count + rng.next_u32_bounded(count_span)).min(remaining as u32);
                for member in 0..group_size {
                    if member != 0 {
                        // NaturalSpawner walks the pack horizontally at its initial Y.
                        let mut step =
                            || rng.next_u32_bounded(6) as i32 - rng.next_u32_bounded(6) as i32;
                        pos = pos.offset(step(), 0, step());
                        let Some(site) = area.site(pos) else {
                            continue;
                        };
                        let refs: Vec<_> = site.structures.iter().map(String::as_str).collect();
                        if !self
                            .spawn_table
                            .spawn_entries(site.biome, &refs, category)
                            .contains(&entry)
                            || !area.kind_spawn_allowed(kind, &site, pos, &mut rng)
                        {
                            continue;
                        }
                    }
                    let center = spawn_center(pos);
                    let bounds = collider.bounding_box(center);
                    if occupied.iter().any(|other| bounds.intersects(other))
                        || !area.has_clearance(bounds)
                    {
                        continue;
                    }
                    if self.spawn_mob_finalized_in(&dim_id, kind, center).is_some() {
                        occupied.push(Collider::for_mob(kind, false).bounding_box(center));
                        remaining -= 1;
                    }
                }
            }
        }
    }
}

fn spawn_air(state: u32) -> bool {
    state == 0
        || matches!(
            GameRegistries::global().block_name_static_from_state(state),
            Some("minecraft:cave_air" | "minecraft:void_air")
        )
}

fn unsafe_spawn_block(state: u32) -> bool {
    crate::entity::physics::is_water(state)
        || matches!(
            GameRegistries::global().block_name_static_from_state(state),
            Some(
                "minecraft:lava"
                    | "minecraft:fire"
                    | "minecraft:soul_fire"
                    | "minecraft:sweet_berry_bush"
                    | "minecraft:cactus"
                    | "minecraft:powder_snow"
                    | "minecraft:wither_rose"
                    | "minecraft:magma_block"
            )
        )
}

fn spawn_center(pos: BlockPos) -> Vec3 {
    Vec3::new(
        f64::from(pos.x) + 0.5,
        f64::from(pos.y),
        f64::from(pos.z) + 0.5,
    )
}

struct SpawnSite {
    biome: u32,
    structures: Vec<String>,
    below_state: u32,
    block_light: u8,
    sky_light: u8,
}

struct SpawnArea<'a> {
    chunks: &'a ChunkManager,
    players: &'a [Vec3],
    category: MobCategory,
    day_time: i64,
    world_spawn: Option<Vec3>,
    is_overworld: bool,
    difficulty: u8,
    seed: i64,
    slime_spawn: SlimeSpawnConfig,
}

impl SpawnArea<'_> {
    fn start(&self, cpos: ChunkPos, rng: &mut Xoroshiro128PlusPlus) -> Option<BlockPos> {
        let category = self.category;
        let handle = self.chunks.get_loaded_sync(cpos)?;
        let chunk = handle.read().expect("chunk lock poisoned");
        let lx = rng.next_u32_bounded(16) as usize;
        let lz = rng.next_u32_bounded(16) as usize;
        let min_y = chunk.min_y();
        let max_y = chunk.max_y();
        let light_table = BlockLightTable::global();
        let mut candidates = Vec::new();
        for y in (min_y + 1..max_y - 2).rev() {
            let feet = chunk.get_block(lx, y, lz);
            let head = chunk.get_block(lx, y + 1, lz);
            let below = chunk.get_block(lx, y - 1, lz);
            if light_table.is_solid(below) && spawn_air(feet) && spawn_air(head) {
                candidates.push(y);
                if category == MobCategory::Creature {
                    break;
                }
            }
        }
        if candidates.is_empty() {
            return None;
        }
        let y = if category == MobCategory::Monster {
            candidates[rng.next_u32_bounded(candidates.len() as u32) as usize]
        } else {
            candidates[0]
        };

        Some(BlockPos::new(
            cpos.x * 16 + lx as i32,
            y,
            cpos.z * 16 + lz as i32,
        ))
    }

    fn site(&self, wpos: BlockPos) -> Option<SpawnSite> {
        let chunks = self.chunks;
        let center = spawn_center(wpos);
        let nearest = self
            .players
            .iter()
            .map(|p| p.distance_squared(center))
            .fold(f64::INFINITY, f64::min);
        if nearest <= MIN_SPAWN_DIST_SQ
            || nearest > MAX_SPAWN_DIST_SQ
            || self.world_spawn.is_some_and(|mut spawn| {
                spawn.y = spawn.y.floor() + 0.5;
                spawn.distance_squared(center) < MIN_SPAWN_DIST_SQ
            })
        {
            return None;
        }
        let cpos = wpos.chunk_pos();
        let handle = chunks.get_loaded_sync(cpos)?;
        let (lx, y, lz) = ((wpos.x & 15) as usize, wpos.y, (wpos.z & 15) as usize);
        let (below_state, block_light, sky_light, biome_id, mut active_structs, ref_anchors) = {
            let chunk = handle.read().expect("chunk lock poisoned");
            let min_y = chunk.min_y();
            if y <= min_y || y + 1 >= chunk.max_y() {
                return None;
            }
            let below_state = chunk.get_block(lx, y - 1, lz);
            if !BlockLightTable::global().is_solid(below_state)
                || unsafe_spawn_block(below_state)
                || !spawn_air(chunk.get_block(lx, y, lz))
                || !spawn_air(chunk.get_block(lx, y + 1, lz))
            {
                return None;
            }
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
            let biome_id = chunk.sections()[sec_idx].get_biome(lx >> 2, local_y >> 2, lz >> 2);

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
        Some(SpawnSite {
            biome: biome_id,
            structures: active_structs,
            below_state,
            block_light,
            sky_light,
        })
    }

    /// Paper per-species `checkSpawnRules` plus the category's light gate.
    fn kind_spawn_allowed(
        &self,
        kind: MobKind,
        site: &SpawnSite,
        pos: BlockPos,
        rng: &mut Xoroshiro128PlusPlus,
    ) -> bool {
        if self.difficulty == 0 && (self.category == MobCategory::Monster || kind.is_cube_mob()) {
            return false;
        }
        if kind.entity_type_name() == "minecraft:slime" {
            return self.slime_spawn_allowed(site, pos, rng);
        }
        match self.category {
            MobCategory::Monster => can_monster_spawn(
                site.block_light,
                site.sky_light,
                self.day_time,
                self.is_overworld,
            ),
            MobCategory::Creature => {
                let ground_name = GameRegistries::global()
                    .block_name_from_state(site.below_state)
                    .unwrap_or_default();
                can_creature_spawn(&ground_name, site.sky_light)
            }
            _ => true,
        }
    }

    /// Paper `Slime.checkSlimeSpawnRules` with Paper surface height, slime chunk,
    /// Spigot slime seed, and moon-phase surface chance config.
    fn slime_spawn_allowed(
        &self,
        site: &SpawnSite,
        pos: BlockPos,
        rng: &mut Xoroshiro128PlusPlus,
    ) -> bool {
        if self.difficulty == 0 {
            return false;
        }
        let cfg = self.slime_spawn;
        let biome_name = GameRegistries::global()
            .biome_name(site.biome)
            .unwrap_or_default();
        let y = f64::from(pos.y);
        if TagRegistry::global().has_tag(
            "worldgen/biome",
            "minecraft:allows_surface_slime_spawns",
            &biome_name,
        ) && y > f64::from(cfg.surface_min_y)
            && y < f64::from(cfg.surface_max_y)
        {
            let phase = self.day_time.div_euclid(24_000).rem_euclid(8) as usize;
            const MOON_BRIGHTNESS: [f32; 8] = [1.0, 0.75, 0.5, 0.25, 0.0, 0.25, 0.5, 0.75];
            let chance = MOON_BRIGHTNESS[phase] * 0.5;
            let max_local_brightness = site
                .block_light
                .max(effective_sky_light(site.sky_light, self.day_time));
            if rng.next_f32() < chance
                && i32::from(max_local_brightness) <= rng.next_u32_bounded(8) as i32
            {
                return true;
            }
        }
        let cpos = pos.chunk_pos();
        let slime_chunk =
            cfg.all_chunks_are_slime_chunks || is_slime_chunk(cpos.x, cpos.z, self.seed, cfg.seed);
        rng.next_u32_bounded(10) == 0 && slime_chunk && y < f64::from(cfg.chunk_max_y)
    }

    // Wide or tall mobs can hit blocks outside the two-block center column; test the
    // actual Paper collision shapes against the same collider used for entity hitboxes.
    fn has_clearance(&self, bounds: Aabb) -> bool {
        let shapes = BlockCollisionTable::global();
        for x in bounds.min_x.floor() as i32..bounds.max_x.ceil() as i32 {
            for z in bounds.min_z.floor() as i32..bounds.max_z.ceil() as i32 {
                let Some(handle) = self.chunks.get_loaded_sync(ChunkPos::new(x >> 4, z >> 4))
                else {
                    return false;
                };
                let chunk = handle.read().expect("chunk lock poisoned");
                if bounds.max_y > f64::from(chunk.max_y()) {
                    return false;
                }
                for y in bounds.min_y.floor() as i32 - 1..bounds.max_y.ceil() as i32 {
                    let state = chunk.get_block((x & 15) as usize, y, (z & 15) as usize);
                    if (f64::from(y + 1) > bounds.min_y && unsafe_spawn_block(state))
                        || shapes.intersects(state, BlockPos::new(x, y, z), &bounds)
                    {
                        return false;
                    }
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::SuperflatGenerator;
    use std::sync::Arc;

    #[tokio::test]
    async fn slime_spawn_rules_follow_paper_config_difficulty_and_heights() {
        let chunks = ChunkManager::in_memory(Arc::new(SuperflatGenerator::default()));
        let regs = GameRegistries::global();
        let swamp = regs.biome_id("minecraft:swamp").unwrap();
        let plains = regs.biome_id("minecraft:plains").unwrap();
        let dirt = regs.block_state_id("minecraft:dirt").unwrap();
        let slime = MobKind::by_name("minecraft:slime").unwrap();
        let magma = MobKind::by_name("minecraft:magma_cube").unwrap();
        let area = SpawnArea {
            chunks: &chunks,
            players: &[],
            category: MobCategory::Monster,
            day_time: 18000,
            world_spawn: None,
            is_overworld: true,
            difficulty: 2,
            seed: 42,
            slime_spawn: SlimeSpawnConfig {
                all_chunks_are_slime_chunks: false,
                seed: 987_234_911,
                surface_min_y: 50,
                surface_max_y: 70,
                chunk_max_y: 40,
            },
        };
        let site = |biome, block_light, sky_light| SpawnSite {
            biome,
            structures: Vec::new(),
            below_state: dirt,
            block_light,
            sky_light,
        };
        let any_allowed = |area: &SpawnArea<'_>, site: &SpawnSite, pos: BlockPos| {
            (0..500).any(|seed| {
                let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
                area.kind_spawn_allowed(slime, site, pos, &mut rng)
            })
        };
        let swamp_night = site(swamp, 0, 15);
        let plains_night = site(plains, 0, 15);
        // Surface swamp slimes can roll in the configured Y band at night.
        assert!(any_allowed(&area, &swamp_night, BlockPos::new(8, 60, 8)));
        assert!(!any_allowed(&area, &swamp_night, BlockPos::new(8, 50, 8)));
        assert!(!any_allowed(&area, &swamp_night, BlockPos::new(8, 70, 8)));
        // Plains above chunk height cannot surface-spawn.
        assert!(!any_allowed(&area, &plains_night, BlockPos::new(8, 60, 8)));
        // Chunk spawns require all-chunks config and Y < maximum.
        let dark_plains = site(plains, 0, 0);
        assert!(!any_allowed(&area, &dark_plains, BlockPos::new(8, 30, 8)));
        let mut all_chunks = area.slime_spawn;
        all_chunks.all_chunks_are_slime_chunks = true;
        let mut area_all = area;
        area_all.slime_spawn = all_chunks;
        assert!(any_allowed(
            &area_all,
            &dark_plains,
            BlockPos::new(8, 30, 8)
        ));
        assert!(!any_allowed(
            &area_all,
            &dark_plains,
            BlockPos::new(8, 40, 8)
        ));
        // Difficulty PEACEFUL blocks cube spawn rules.
        area_all.difficulty = 0;
        assert!(!any_allowed(
            &area_all,
            &swamp_night,
            BlockPos::new(8, 60, 8)
        ));
        assert!(!any_allowed(
            &area_all,
            &dark_plains,
            BlockPos::new(8, 30, 8)
        ));
        let mut magma_rng = Xoroshiro128PlusPlus::from_seed(7);
        assert!(!area_all.kind_spawn_allowed(
            magma,
            &dark_plains,
            BlockPos::new(8, 30, 8),
            &mut magma_rng
        ));
        area_all.difficulty = 2;
        assert!(area_all.kind_spawn_allowed(
            magma,
            &dark_plains,
            BlockPos::new(8, 30, 8),
            &mut magma_rng
        ));
    }

    #[tokio::test]
    async fn cave_air_allows_packs_but_fences_liquids_and_hazards_block_wide_spawns() {
        let chunks = ChunkManager::in_memory(Arc::new(SuperflatGenerator::default()));
        let handle = chunks.get_or_load_chunk(ChunkPos::ZERO).await.unwrap();
        let regs = GameRegistries::global();
        let cave = regs.block_state_id("minecraft:cave_air").unwrap();
        {
            let mut chunk = handle.write().unwrap();
            for x in 0..16 {
                for z in 0..16 {
                    chunk.set_block(x, -48, z, cave);
                    chunk.set_block(x, -47, z, cave);
                }
            }
        }
        let mut area = SpawnArea {
            chunks: &chunks,
            players: &[Vec3::new(50., -48., 8.)],
            category: MobCategory::Monster,
            day_time: 18000,
            world_spawn: Some(Vec3::new(80., -48., 8.)),
            is_overworld: true,
            difficulty: 2,
            seed: 0,
            slime_spawn: SlimeSpawnConfig::default(),
        };
        let pos = area
            .start(ChunkPos::ZERO, &mut Xoroshiro128PlusPlus::from_seed(123))
            .unwrap();
        assert!(area.site(pos).is_some());
        area.world_spawn = Some(spawn_center(pos));
        assert!(area.site(pos).is_none());
        let bounds =
            Collider::for_mob(MobKind::Spider, false).bounding_box(Vec3::new(8.5, -48., 8.5));
        assert!(area.has_clearance(bounds));
        for (name, y) in [
            ("water", -48),
            ("lava", -48),
            ("fire", -48),
            ("sweet_berry_bush", -48),
            ("oak_fence", -49),
            ("cobblestone_wall", -49),
        ] {
            let state = regs.block_state_id(&format!("minecraft:{name}")).unwrap();
            // Only a connected arm reaches into the outer 0.2 blocks of the spider.
            let props = crate::core::BlockStateTable::global();
            let state = match name {
                "oak_fence" => props.with_property(state, "west", "true"),
                "cobblestone_wall" => props.with_property(state, "west", "low"),
                _ => state,
            };
            let old = handle.write().unwrap().set_block(9, y, 8, state).unwrap();
            assert!(!area.has_clearance(bounds), "{name}");
            handle.write().unwrap().set_block(9, y, 8, old);
        }
        assert_eq!(MobKind::MagmaCube.spawn_dimensions(), (1.04, 2.08));
        assert_eq!(MobKind::MagmaCube.max_health(), 1.);
        assert_eq!(MobKind::MagmaCube.attack_damage(), 3.);
    }
}
