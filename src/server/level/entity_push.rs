//! Paper LivingEntity.pushEntities runs after each actor's travel. A later
//! actor can therefore move using the impulse from an earlier actor.
use super::world_sim::OwnedDimChunkCache;
use crate::core::Vec3;
use crate::entity::physics::contact;
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, EntityStore, GameMode, LivingStats,
    MobCore, MobKind, PlayerState, Transform, Velocity,
};
use std::collections::HashMap;

const MAX_COLLISIONS: usize = 8;
const MAX_CRAMMING: usize = 24;

/// Runtime team membership for the collision selector. Team names are represented
/// by caller-assigned IDs. Rule names follow the Paper protocol.
#[derive(Clone, Copy)]
pub struct CollisionTeam {
    pub id: u32,
    pub rule: CollisionRule,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CollisionRule {
    Always,
    Never,
    PushOwnTeam,
    PushOtherTeams,
}

fn allowed(a: Option<CollisionTeam>, b: Option<CollisionTeam>) -> bool {
    let allied = matches!((a,b), (Some(x),Some(y)) if x.id==y.id);
    [a, b].into_iter().flatten().all(|t| match t.rule {
        CollisionRule::Always => true,
        CollisionRule::Never => false,
        CollisionRule::PushOwnTeam => !allied,
        CollisionRule::PushOtherTeams => allied,
    })
}

fn impulse(a: Vec3, b: Vec3) -> Vec3 {
    let (x, z) = (b.x - a.x, b.z - a.z);
    let d = x.abs().max(z.abs());
    if d < f64::from(0.01_f32) {
        return Vec3::ZERO;
    }
    let root = d.sqrt();
    let scale = (1.0 / root).min(1.0);
    Vec3::new(
        x / root * scale * f64::from(0.05_f32),
        0.,
        z / root * scale * f64::from(0.05_f32),
    )
}

type Cell = (i32, i32, i32);
fn cell(x: f64, y: f64, z: f64) -> Cell {
    (
        (x.floor() as i32) >> 2,
        (y.floor() as i32) >> 2,
        (z.floor() as i32) >> 2,
    )
}

struct Body {
    id: EntityId,
    pos: Vec3,
    col: Collider,
    team: Option<CollisionTeam>,
    vehicle: Option<EntityId>,
    active: bool,
    mob: bool,
    eligible: bool,
    pushable: bool,
    count: usize,
}

impl Body {
    fn cell(&self) -> Cell {
        cell(self.pos.x, self.pos.y, self.pos.z)
    }
}

#[derive(Default)]
pub(super) struct PushGrid {
    bodies: Vec<Body>,
    cells: HashMap<Cell, Vec<usize>>,
    width: f64,
    height: f64,
}

impl PushGrid {
    pub fn collect(
        entities: &EntityStore,
        cache: &mut OwnedDimChunkCache,
        counts: &mut HashMap<EntityId, usize>,
    ) -> HashMap<String, Self> {
        let mut grids = HashMap::new();
        for (ident, tf, col, act, living, player, mob, team, mount) in entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &Collider,
                &ActivationState,
                &LivingStats,
                Option<&PlayerState>,
                Option<&MobCore>,
                Option<&CollisionTeam>,
                Option<&crate::entity::MobMount>,
            )>()
            .iter()
        {
            if living.dead
                || (player.is_none() && mob.is_none())
                || player.is_some_and(|p| p.game_mode == GameMode::Spectator)
            {
                continue;
            }
            let grid = grids
                .entry(ident.dimension.clone())
                .or_insert_with(Self::default);
            let pos = tf.position;
            let eligible = !mob.is_some_and(|m| m.mob_kind == MobKind::Bat)
                && !team.is_some_and(|t| t.rule == CollisionRule::Never);
            let chunks = cache.for_dim(&ident.dimension);
            let pushable = eligible
                && chunks.is_loaded(pos.block_pos().chunk_pos())
                && !contact::climbable(chunks.get_block(pos.block_pos()));
            grid.width = grid.width.max(col.half_width);
            grid.height = grid.height.max(col.height);
            grid.bodies.push(Body {
                id: ident.id,
                pos,
                col: *col,
                team: team.copied(),
                vehicle: player
                    .and_then(|p| p.riding_vehicle_id)
                    .or_else(|| mount.and_then(|m| m.vehicle_id)),
                active: act.active || player.is_some(),
                mob: mob.is_some(),
                eligible,
                pushable,
                count: counts.get(&ident.id).copied().unwrap_or(0),
            });
        }
        counts.clear();
        for grid in grids.values_mut() {
            grid.bodies.sort_unstable_by_key(|b| b.id);
            for (i, b) in grid.bodies.iter().enumerate() {
                grid.cells.entry(b.cell()).or_default().push(i);
            }
        }
        grids
    }

    pub fn len(&self) -> usize {
        self.bodies.len()
    }
    pub fn actor(&self, i: usize) -> Option<(EntityId, bool)> {
        let b = &self.bodies[i];
        b.active.then_some((b.id, b.mob))
    }
    pub fn save_counts(self, counts: &mut HashMap<EntityId, usize>) {
        counts.extend(
            self.bodies
                .into_iter()
                .filter(|b| b.count > 0)
                .map(|b| (b.id, b.count)),
        );
    }

    pub fn moved(&mut self, i: usize, pos: Vec3, pushable: bool) {
        let body = &mut self.bodies[i];
        let old = body.cell();
        body.pos = pos;
        body.pushable = body.eligible && pushable;
        if body.cell() != old {
            // Each actor moves once. Ignore the stale entry during lookup.
            self.cells.entry(body.cell()).or_default().push(i);
        }
    }

    pub fn push(&mut self, i: usize, entities: &EntityStore, roll: bool) -> bool {
        let a = &self.bodies[i];
        if !a.pushable {
            return false;
        }
        let bounds = a.col.bounding_box(a.pos);
        // Index feet once, expanding the search by the largest possible target.
        let lo = cell(
            bounds.min_x - self.width,
            bounds.min_y - self.height,
            bounds.min_z - self.width,
        );
        let hi = cell(
            bounds.max_x + self.width,
            bounds.max_y,
            bounds.max_z + self.width,
        );
        let mut neighbors = [0; MAX_COLLISIONS];
        let mut n = 0;
        let mut non_passengers = 0;
        let budget = MAX_COLLISIONS.saturating_sub(a.count.saturating_sub(MAX_COLLISIONS));
        'scan: for x in lo.0..=hi.0 {
            for y in lo.1..=hi.1 {
                for z in lo.2..=hi.2 {
                    let key = (x, y, z);
                    let Some(ids) = self.cells.get(&key) else {
                        continue;
                    };
                    for &j in ids {
                        let b = &self.bodies[j];
                        if i == j
                            || !b.pushable
                            || b.cell() != key
                            || !allowed(a.team, b.team)
                            || !bounds.intersects(&b.col.bounding_box(b.pos))
                        {
                            continue;
                        }
                        if n < budget {
                            neighbors[n] = j;
                        }
                        n += 1;
                        non_passengers += usize::from(b.vehicle.is_none());
                        if n >= budget && (!roll || non_passengers >= MAX_CRAMMING) {
                            break 'scan;
                        }
                    }
                }
            }
        }
        if n == 0 {
            return false;
        }
        self.bodies[i].count = self.bodies[i].count.saturating_sub(MAX_COLLISIONS);
        for &j in &neighbors[..n.min(budget)] {
            self.bodies[i].count += 1;
            self.bodies[j].count += 1;
            let (a, b) = (&self.bodies[i], &self.bodies[j]);
            if a.vehicle == Some(b.id)
                || b.vehicle == Some(a.id)
                || (a.vehicle.is_some() && a.vehicle == b.vehicle)
            {
                continue;
            }
            let delta = impulse(a.pos, b.pos);
            for (id, sign) in [(a.id, -1.), (b.id, 1.)] {
                if let Some(mut v) = entities.get_comp_mut::<Velocity>(id) {
                    v.x += sign * delta.x;
                    v.z += sign * delta.z;
                }
            }
        }
        roll && non_passengers >= MAX_CRAMMING
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::level::ServerLevel;
    use crate::server::tick::TickMetrics;
    use crate::world::{ChunkManager, DIM_OVERWORLD, SuperflatGenerator};
    use std::sync::{Arc, atomic::AtomicI32};

    fn level() -> ServerLevel {
        ServerLevel::new(
            Arc::new(ChunkManager::in_memory(Arc::new(
                SuperflatGenerator::default(),
            ))),
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(1000)),
            tokio::sync::watch::channel(false).0,
        )
        .0
    }

    async fn grid(l: &mut ServerLevel) -> PushGrid {
        for x in 0..2 {
            l.chunks
                .get_or_load_chunk(crate::core::ChunkPos::new(x, 0))
                .await
                .unwrap();
        }
        PushGrid::collect(
            &l.entities,
            &mut OwnedDimChunkCache::new(&l.dimensions, &l.chunks),
            &mut l.collision_counts,
        )
        .remove(DIM_OVERWORLD)
        .unwrap()
    }

    #[test]
    fn selector_checks_both_teams_and_impulse_uses_largest_axis() {
        use CollisionRule::*;
        let team = |id, rule| Some(CollisionTeam { id, rule });
        for (rule, same, other) in [
            (Always, true, true),
            (Never, false, false),
            (PushOwnTeam, false, true),
            (PushOtherTeams, true, false),
        ] {
            for (id, expected) in [(1, same), (2, other)] {
                let (a, b) = (team(1, rule), team(id, Always));
                assert_eq!(allowed(a, b), expected);
                assert_eq!(allowed(b, a), expected);
            }
        }
        assert_eq!(
            impulse(Vec3::ZERO, Vec3::new(0.009, 10., 0.009)),
            Vec3::ZERO
        );
        let v = impulse(Vec3::ZERO, Vec3::new(0.25, 4., -0.125));
        assert_eq!(v, Vec3::new(0.025_f32.into(), 0., (-0.0125_f32).into()));
        assert_eq!(
            impulse(Vec3::ZERO, Vec3::new(4., 1., 2.)).x,
            f64::from(0.05_f32)
        );
    }

    #[tokio::test]
    async fn seam_push_is_applied_before_the_second_actor_moves() {
        let mut l = level();
        let mut ids = Vec::new();
        for x in [-16.125, -15.875] {
            let p = Vec3::new(x, 90., 0.);
            l.chunks
                .get_or_load_chunk(p.block_pos().chunk_pos())
                .await
                .unwrap();
            let id = l.spawn_mob(MobKind::Pig, p).unwrap();
            l.set_entity_active(id, true);
            l.set_entity_on_ground(id, false);
            ids.push(id);
        }
        l.tick_mob_physics();
        assert_eq!(l.entity_position(ids[0]).unwrap().x, -16.125);
        assert!((l.entity_position(ids[1]).unwrap().x + 15.85).abs() < 1e-7);
        // The second actor subtracts the cap from its incoming count before pushing.
        assert_eq!(l.collision_counts[&ids[0]], 2);
        assert_eq!(l.collision_counts[&ids[1]], 1);
        assert!(l.entity_velocity(ids[0]).unwrap().x < -0.05);
    }

    #[tokio::test]
    async fn moved_actor_is_counted_once_and_shared_vehicle_prevents_push() {
        let mut l = level();
        let a = l.spawn_mob(MobKind::Pig, Vec3::new(15.9, 90., 0.)).unwrap();
        let b = l.spawn_mob(MobKind::Pig, Vec3::new(16.3, 90., 0.)).unwrap();
        let mut g = grid(&mut l).await;
        g.moved(0, Vec3::new(16.1, 90., 0.), true);
        g.bodies[0].vehicle = Some(17);
        g.bodies[1].vehicle = Some(17);
        g.push(1, &l.entities, false);
        assert_eq!(g.bodies[1].count, 1);
        assert_eq!(l.entity_velocity(a), Some(Vec3::ZERO));
        g.bodies[1].vehicle = None;
        g.push(1, &l.entities, false);
        let v = l.entity_velocity(a).unwrap();
        assert!(v.x < 0.);
        assert_eq!(v.x, -l.entity_velocity(b).unwrap().x);
    }

    #[tokio::test]
    #[ignore = "manual dense P4 query benchmark"]
    async fn dense_push_and_blast_query_benchmark() {
        let mut l = level();
        for cx in 0..=1 {
            for cz in 0..=1 {
                l.chunks
                    .get_or_load_chunk(crate::core::ChunkPos::new(cx, cz))
                    .await
                    .unwrap();
            }
        }
        let mut spawned = 0;
        'spawn: for x in 0..20 {
            for z in 0..20 {
                let pos = Vec3::new(4.5 + x as f64 * 0.25, 90., 4.5 + z as f64 * 0.25);
                if l.spawn_mob(MobKind::Pig, pos).is_none() {
                    break 'spawn;
                }
                spawned += 1;
            }
        }
        let start = std::time::Instant::now();
        let mut grid = grid(&mut l).await;
        for i in 0..grid.len() {
            grid.push(i, &l.entities, false);
        }
        let push_us = start.elapsed().as_secs_f64() * 1e6;
        let start = std::time::Instant::now();
        let hit_players = l.blast_living(DIM_OVERWORLD, None, Vec3::new(6.9, 90., 6.9), 4.);
        let blast_us = start.elapsed().as_secs_f64() * 1e6;
        println!(
            "dense P4: entities={spawned} push={push_us:.0} us blast={blast_us:.0} us hit_players={}",
            hit_players.len()
        );
        assert!(spawned >= 300);
    }

    #[tokio::test]
    async fn cramming_counts_non_passengers_beyond_the_push_cap() {
        let mut l = level();
        for _ in 0..=24 {
            l.spawn_mob(MobKind::Pig, Vec3::new(1., 90., 1.)).unwrap();
        }
        let mut g = grid(&mut l).await;
        assert!(!g.push(0, &l.entities, false));
        assert_eq!(g.bodies[0].count, 8);
        g.bodies[24].vehicle = Some(1);
        assert!(!g.push(0, &l.entities, true));
        g.bodies[24].vehicle = None;
        g.bodies[0].count = 15;
        assert!(g.push(0, &l.entities, true));
        assert_eq!(g.bodies[0].count, 8);
        assert_eq!(g.bodies[1].count, 3);
        assert_eq!(g.bodies[2].count, 2);
        let id = g.bodies[0].id;
        let health = l.entity_health(id).unwrap();
        assert!(l.hurt(id, None, crate::api::DamageKind::Cramming, 6.));
        assert_eq!(l.entity_health(id), Some(health - 6.));
    }
}
