//! Intra-dimension regionized parallel tick scheduler (`RegionPartitioner` + `RegionScheduler`),
//! laying a zero-`unsafe` Folia-style foundation for scaling dispersed player clusters across CPU cores.
//!
//! Active chunks within Chebyshev distance `<= MERGE_DISTANCE_CHUNKS` are merged via Union-Find
//! into disjoint connected components (`TickRegion`). When 2 or more regions exist in a dimension,
//! per-region physics/AI/projectile deltas are computed in parallel via `rayon` over isolated
//! `TickChunkCache` views and committed deterministically on the main actor thread.

use std::collections::{HashMap, HashSet};

use rayon::prelude::*;

use crate::core::{BlockPos, ChunkPos, GameplayTables, Vec3};
use crate::entity::{
    ActivationState, EntityId, EntityIdentity, EntityKind, EntityStore, MobCore, MobKind,
    ProjectileData, Transform, Velocity,
};
use crate::world::{BlockLightTable, ChunkHandle, ChunkManager, TickChunkCache};

/// Maximum Chebyshev chunk distance between two active chunks that merges them into one region
/// (provides a 2-chunk safety buffer on each side).
pub const DEFAULT_REGION_MERGE_DISTANCE: i32 = 4;

/// A spatially disjoint connected component of active chunks and the entities inside it.
#[derive(Debug, Clone)]
pub struct TickRegion {
    pub id: usize,
    pub chunks: HashSet<ChunkPos>,
    pub entities: Vec<EntityId>,
}

/// Union-Find partitioner grouping active chunks and their entities into disjoint `TickRegion`s.
pub struct RegionPartitioner;

impl RegionPartitioner {
    /// Partitions `active_chunks` (and all entities in `dim_id`) into disjoint `TickRegion`s
    /// where any two chunks within Chebyshev distance `<= merge_distance` share a region.
    pub fn partition(
        active_chunks: &[ChunkPos],
        entities: &EntityStore,
        dim_id: &str,
        merge_distance: i32,
    ) -> Vec<TickRegion> {
        let mut unique_chunks: Vec<ChunkPos> = active_chunks.to_vec();
        // Also include chunks currently occupied by active entities in this dimension.
        for (ident, tf, act) in entities
            .query::<(&EntityIdentity, &Transform, &ActivationState)>()
            .iter()
        {
            if ident.dimension == dim_id && act.active {
                unique_chunks.push(tf.position.block_pos().chunk_pos());
            }
        }
        unique_chunks.sort_by_key(|c| (c.x, c.z));
        unique_chunks.dedup();

        let n = unique_chunks.len();
        if n == 0 {
            return Vec::new();
        }

        let mut parent: Vec<usize> = (0..n).collect();
        let mut rank: Vec<u8> = vec![0; n];

        fn find(parent: &mut [usize], mut x: usize) -> usize {
            while parent[x] != x {
                parent[x] = parent[parent[x]];
                x = parent[x];
            }
            x
        }

        fn union(parent: &mut [usize], rank: &mut [u8], a: usize, b: usize) {
            let ra = find(parent, a);
            let rb = find(parent, b);
            if ra == rb {
                return;
            }
            if rank[ra] < rank[rb] {
                parent[ra] = rb;
            } else if rank[ra] > rank[rb] {
                parent[rb] = ra;
            } else {
                parent[rb] = ra;
                rank[ra] += 1;
            }
        }

        // Spatial lookup map for O(n * (2d+1)^2) merging when chunk counts are large,
        // or direct pairwise check when small.
        if n <= 64 {
            for i in 0..n {
                for j in (i + 1)..n {
                    let dist = (unique_chunks[i].x - unique_chunks[j].x)
                        .abs()
                        .max((unique_chunks[i].z - unique_chunks[j].z).abs());
                    if dist <= merge_distance {
                        union(&mut parent, &mut rank, i, j);
                    }
                }
            }
        } else {
            let index_by_pos: HashMap<ChunkPos, usize> = unique_chunks
                .iter()
                .enumerate()
                .map(|(i, &p)| (p, i))
                .collect();
            for (i, &pos) in unique_chunks.iter().enumerate() {
                for dz in -merge_distance..=merge_distance {
                    for dx in -merge_distance..=merge_distance {
                        if dx == 0 && dz == 0 {
                            continue;
                        }
                        let nb = ChunkPos::new(pos.x + dx, pos.z + dz);
                        if let Some(&j) = index_by_pos.get(&nb) {
                            union(&mut parent, &mut rank, i, j);
                        }
                    }
                }
            }
        }

        let mut root_to_region: HashMap<usize, usize> = HashMap::new();
        let mut regions: Vec<TickRegion> = Vec::new();
        let mut chunk_to_region: HashMap<ChunkPos, usize> = HashMap::with_capacity(n);

        for (i, &pos) in unique_chunks.iter().enumerate() {
            let root = find(&mut parent, i);
            let region_idx = *root_to_region.entry(root).or_insert_with(|| {
                let idx = regions.len();
                regions.push(TickRegion {
                    id: idx,
                    chunks: HashSet::new(),
                    entities: Vec::new(),
                });
                idx
            });
            regions[region_idx].chunks.insert(pos);
            chunk_to_region.insert(pos, region_idx);
        }

        for (ident, tf, act) in entities
            .query::<(&EntityIdentity, &Transform, &ActivationState)>()
            .iter()
        {
            if ident.dimension != dim_id || !act.active {
                continue;
            }
            let cpos = tf.position.block_pos().chunk_pos();
            if let Some(&ridx) = chunk_to_region.get(&cpos) {
                regions[ridx].entities.push(ident.id);
            }
        }

        for region in &mut regions {
            region.entities.sort_unstable();
        }
        regions
    }
}

/// Read-only snapshot of an entity inside a `TickRegion` for lock-free Rayon simulation.
#[derive(Debug, Clone)]
pub struct RegionEntitySnapshot {
    pub id: EntityId,
    pub kind: EntityKind,
    pub mob_kind: Option<MobKind>,
    pub position: Vec3,
    pub velocity: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
    pub projectile_gravity: Option<f64>,
}

/// Disjoint per-region simulation output committed sequentially at the tick barrier.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct RegionTickDelta {
    pub region_id: usize,
    /// `(entity_id, new_pos, new_vel, on_ground)` updates computed for entities in this region.
    pub transform_updates: Vec<(EntityId, Vec3, Vec3, bool)>,
    /// Projectiles that struck a solid block in this region: `(entity_id, hit_pos)`.
    pub projectile_block_hits: Vec<(EntityId, Vec3)>,
}

/// Prepared immutable work package for one `TickRegion`.
pub struct RegionWorkItem {
    pub region_id: usize,
    pub entities: Vec<RegionEntitySnapshot>,
    pub player_positions: Vec<Vec3>,
    pub chunk_handles: HashMap<ChunkPos, ChunkHandle>,
}

/// Safe staged parallel executor for `TickRegion`s (zero `unsafe`, deterministic barrier commit).
pub struct RegionScheduler;

impl RegionScheduler {
    /// Builds disjoint `RegionWorkItem`s from `regions`, `entities`, and `chunks`.
    pub fn prepare(
        regions: &[TickRegion],
        entities: &EntityStore,
        chunks: &ChunkManager,
    ) -> Vec<RegionWorkItem> {
        let loaded = chunks.snapshot_loaded_handles();
        regions
            .iter()
            .map(|region| {
                let mut snaps = Vec::with_capacity(region.entities.len());
                let mut player_positions = Vec::new();
                for &eid in &region.entities {
                    let mut q = entities.query_one::<(
                        &EntityIdentity,
                        &Transform,
                        &Velocity,
                        Option<&MobCore>,
                        Option<&ProjectileData>,
                    )>(eid);
                    let Ok((ident, tf, vel, mob_core, projectile)) = q.get() else {
                        continue;
                    };
                    if ident.kind == EntityKind::Player {
                        player_positions.push(tf.position);
                    }
                    snaps.push(RegionEntitySnapshot {
                        id: ident.id,
                        kind: ident.kind,
                        mob_kind: mob_core.map(|m| m.mob_kind),
                        position: tf.position,
                        velocity: vel.0,
                        yaw: tf.yaw,
                        pitch: tf.pitch,
                        on_ground: tf.on_ground,
                        projectile_gravity: projectile.map(|p| p.kind.gravity()),
                    });
                }

                // Collect chunk handles for this region plus a 1-chunk border for safe reads.
                let mut region_handles = HashMap::with_capacity(region.chunks.len() * 2);
                for &cpos in &region.chunks {
                    for dz in -1..=1 {
                        for dx in -1..=1 {
                            let nb = ChunkPos::new(cpos.x + dx, cpos.z + dz);
                            if let Some(h) = loaded.get(&nb) {
                                region_handles
                                    .entry(nb)
                                    .or_insert_with(|| std::sync::Arc::clone(h));
                            }
                        }
                    }
                }

                RegionWorkItem {
                    region_id: region.id,
                    entities: snaps,
                    player_positions,
                    chunk_handles: region_handles,
                }
            })
            .collect()
    }

    /// Executes one region's physics/AI step over its isolated `TickChunkCache`.
    pub fn tick_single_region(item: &RegionWorkItem) -> RegionTickDelta {
        let mut delta = RegionTickDelta {
            region_id: item.region_id,
            ..Default::default()
        };
        let mut cache = TickChunkCache::from_handles(item.chunk_handles.clone());
        let light_table = BlockLightTable::global();
        let tables = GameplayTables::global();

        for ent in &item.entities {
            match ent.kind {
                EntityKind::Mob => {
                    let flying = matches!(
                        ent.mob_kind,
                        Some(MobKind::Bat | MobKind::Blaze | MobKind::GlowSquid)
                    );
                    let mut pos = ent.position;
                    let mut on_ground = ent.on_ground;

                    // Gravity check against isolated chunk cache
                    if !flying {
                        let below = BlockPos::new(
                            pos.x.floor() as i32,
                            (pos.y - 0.1).floor() as i32,
                            pos.z.floor() as i32,
                        );
                        let below_state = cache.get_block(below);
                        if !light_table.is_solid(below_state) {
                            pos.y -= 0.4;
                            on_ground = false;
                        } else {
                            on_ground = true;
                        }
                    }

                    // Simple steering toward nearest player within 16 blocks inside this region
                    if ent.mob_kind.is_some_and(|k| k.is_hostile())
                        && let Some(target) = item
                            .player_positions
                            .iter()
                            .copied()
                            .filter(|p| p.distance_squared(pos) <= 256.0)
                            .min_by(|a, b| {
                                a.distance_squared(pos).total_cmp(&b.distance_squared(pos))
                            })
                    {
                        let dx = target.x - pos.x;
                        let dz = target.z - pos.z;
                        let dist = (dx * dx + dz * dz).sqrt();
                        if dist > 1.5 {
                            let step = 0.23_f64.min(dist);
                            let next_x = pos.x + dx / dist * step;
                            let next_z = pos.z + dz / dist * step;
                            let foot = BlockPos::new(
                                next_x.floor() as i32,
                                pos.y.floor() as i32,
                                next_z.floor() as i32,
                            );
                            if !light_table.is_solid(cache.get_block(foot)) {
                                pos.x = next_x;
                                pos.z = next_z;
                            }
                        }
                    }

                    if pos != ent.position || on_ground != ent.on_ground {
                        delta
                            .transform_updates
                            .push((ent.id, pos, ent.velocity, on_ground));
                    }
                }
                EntityKind::Projectile => {
                    let gravity = ent.projectile_gravity.unwrap_or(0.05);
                    let new_vel =
                        Vec3::new(ent.velocity.x, ent.velocity.y - gravity, ent.velocity.z);
                    let new_pos = Vec3::new(
                        ent.position.x + new_vel.x,
                        ent.position.y + new_vel.y,
                        ent.position.z + new_vel.z,
                    );
                    let bp = BlockPos::new(
                        new_pos.x.floor() as i32,
                        new_pos.y.floor() as i32,
                        new_pos.z.floor() as i32,
                    );
                    let state = cache.get_block(bp);
                    if state != 0 && tables.block_destroy_speed(state) > 0.0 {
                        delta.projectile_block_hits.push((ent.id, new_pos));
                    } else {
                        delta
                            .transform_updates
                            .push((ent.id, new_pos, new_vel, false));
                    }
                }
                EntityKind::Item
                | EntityKind::Player
                | EntityKind::FallingBlock
                | EntityKind::PrimedTnt
                | EntityKind::ExperienceOrb
                | EntityKind::Vehicle => {}
            }
        }

        delta
    }

    /// Executes all `items` sequentially (used for single-region fast path and equivalence tests).
    pub fn execute_serial(items: &[RegionWorkItem]) -> Vec<RegionTickDelta> {
        items.iter().map(Self::tick_single_region).collect()
    }

    /// Executes all `items` in parallel across Rayon worker threads when `items.len() >= 2`,
    /// preserving exact deterministic order by `region_id`.
    pub fn execute_parallel(items: &[RegionWorkItem]) -> Vec<RegionTickDelta> {
        if items.len() <= 1 {
            return Self::execute_serial(items);
        }
        items.par_iter().map(Self::tick_single_region).collect()
    }

    /// Barrier commit: applies all `deltas` onto `entities` in deterministic `region_id` order
    /// and returns all projectile block hits `(entity_id, hit_pos)` for caller cleanup/effects.
    pub fn commit(deltas: &[RegionTickDelta], entities: &mut EntityStore) -> Vec<(EntityId, Vec3)> {
        let mut block_hits = Vec::new();
        for delta in deltas {
            for &(eid, new_pos, new_vel, on_ground) in &delta.transform_updates {
                if let Some((tf, vel)) =
                    entities.query_one_mut::<(&mut Transform, &mut Velocity)>(eid)
                {
                    vel.0 = new_vel;
                    tf.set_transform(new_pos, None, None, on_ground);
                }
            }
            for &(eid, hit_pos) in &delta.projectile_block_hits {
                if let Some((tf, vel)) =
                    entities.query_one_mut::<(&mut Transform, &mut Velocity)>(eid)
                {
                    vel.0 = Vec3::ZERO;
                    tf.set_transform(hit_pos, None, None, true);
                }
                block_hits.push((eid, hit_pos));
            }
        }
        block_hits
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use uuid::Uuid;

    use super::*;
    use crate::world::{DIM_OVERWORLD, SuperflatGenerator};

    #[tokio::test]
    async fn partitions_four_dispersed_clusters_and_parallel_matches_serial_exactly() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));

        // 4 clusters separated by 500 blocks each (~31 chunks apart, >> merge distance 4)
        let centers = [
            Vec3::new(0.5, -48.0, 0.5),
            Vec3::new(500.5, -48.0, 0.5),
            Vec3::new(0.5, -48.0, 500.5),
            Vec3::new(500.5, -48.0, 500.5),
        ];

        let mut entities = EntityStore::new();
        let mut active_chunks = Vec::new();
        let mut next_id = 1;
        for (idx, &center) in centers.iter().enumerate() {
            let cpos = center.block_pos().chunk_pos();
            chunks.get_or_load_chunk(cpos).await.unwrap();
            active_chunks.push(cpos);

            let pid = next_id;
            next_id += 1;
            let puuid = Uuid::new_v4();
            entities.spawn_bundle(
                pid,
                puuid,
                crate::entity::PlayerBundle::new(
                    pid,
                    puuid,
                    format!("P{idx}"),
                    Vec::new(),
                    DIM_OVERWORLD.to_owned(),
                    center,
                    4,
                ),
            );

            for m in 0..10 {
                let mid = next_id;
                next_id += 1;
                let muuid = Uuid::new_v4();
                let mob_pos = Vec3::new(center.x + 5.0 + f64::from(m) * 0.5, center.y, center.z);
                entities.with_spawn_builder(mid, muuid, |b| {
                    crate::entity::build_mob_entity(
                        b,
                        mid,
                        muuid,
                        DIM_OVERWORLD.to_owned(),
                        MobKind::Zombie,
                        mob_pos,
                    );
                });
            }
        }

        let regions = RegionPartitioner::partition(
            &active_chunks,
            &entities,
            DIM_OVERWORLD,
            DEFAULT_REGION_MERGE_DISTANCE,
        );
        assert_eq!(regions.len(), 4, "4 dispersed clusters must form 4 regions");

        let work = RegionScheduler::prepare(&regions, &entities, &chunks);
        let serial_deltas = RegionScheduler::execute_serial(&work);
        let parallel_deltas = RegionScheduler::execute_parallel(&work);

        assert_eq!(serial_deltas, parallel_deltas);
        assert!(
            parallel_deltas
                .iter()
                .all(|d| !d.transform_updates.is_empty()),
            "every region should compute mob movement updates"
        );
    }
}
