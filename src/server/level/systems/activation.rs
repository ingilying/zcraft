use super::super::DimensionWorld;
use crate::core::{ChunkPos, Vec3};
use crate::entity::{
    ActivationState, EntityId, EntityIdentity, EntityKind, EntityStore, GameMode, Leashable,
    MobCombatTarget, MobCore, MobKind, PlayerState, Transform,
};
use crate::server::config::EntityActivationConfig;
use std::collections::{HashMap, HashSet};

/// Ticks an entity stays active after its last in-range player left (wake-up immunity).
pub(in crate::server::level) const WAKE_UP_IMMUNITY_TICKS: u64 = 20;

/// Largest chunk radius still served by the per-chunk player buckets; wider activation ranges
/// fall back to a flat scan of the dimension's players.
const MAX_BUCKET_RADIUS: i32 = 4;

/// Player counts up to this are cheaper to scan flat than to look up per chunk.
const FLAT_SCAN_MAX_PLAYERS: usize = 16;

/// Player positions of one dimension, bucketed by chunk for range queries.
#[derive(Debug, Default)]
struct PlayerIndex {
    flat: Vec<Vec3>,
    by_chunk: HashMap<ChunkPos, Vec<Vec3>>,
}

impl PlayerIndex {
    fn insert(&mut self, position: Vec3) {
        self.flat.push(position);
        self.by_chunk
            .entry(position.block_pos().chunk_pos())
            .or_default()
            .push(position);
    }

    /// Whether any player is within `range` blocks of `position`.
    fn within(&self, position: Vec3, range: f64) -> bool {
        let range_sq = range * range;
        let radius = (range / 16.0).ceil() as i32;
        if radius > MAX_BUCKET_RADIUS || self.flat.len() <= FLAT_SCAN_MAX_PLAYERS {
            return self
                .flat
                .iter()
                .any(|p| p.distance_squared(position) <= range_sq);
        }
        let chunk = position.block_pos().chunk_pos();
        for cx in (chunk.x - radius)..=(chunk.x + radius) {
            for cz in (chunk.z - radius)..=(chunk.z + radius) {
                if let Some(players) = self.by_chunk.get(&ChunkPos::new(cx, cz))
                    && players
                        .iter()
                        .any(|p| p.distance_squared(position) <= range_sq)
                {
                    return true;
                }
            }
        }
        false
    }
}

/// Paper `ActivationType.activationTypeFor` classification for mobs.
fn mob_activation_range(cfg: &EntityActivationConfig, mob_kind: MobKind) -> Option<u32> {
    let name = mob_kind.entity_type_name();
    // ActivationRange.initializeEntityActivationState: bosses are always active.
    if matches!(name, "minecraft:ender_dragon" | "minecraft:wither") {
        return None;
    }
    let blocks = if matches!(
        name,
        "minecraft:cod"
            | "minecraft:salmon"
            | "minecraft:tropical_fish"
            | "minecraft:pufferfish"
            | "minecraft:tadpole"
            | "minecraft:squid"
            | "minecraft:glow_squid"
            | "minecraft:dolphin"
            | "minecraft:nautilus"
            | "minecraft:zombie_nautilus"
    ) {
        cfg.water
    } else if mob_kind == MobKind::Villager {
        cfg.villagers
    } else if matches!(mob_kind, MobKind::Ghast | MobKind::Phantom) {
        cfg.flying_monsters
    } else if matches!(
        name,
        "minecraft:evoker"
            | "minecraft:illusioner"
            | "minecraft:pillager"
            | "minecraft:ravager"
            | "minecraft:vindicator"
            | "minecraft:witch"
    ) {
        cfg.raiders
    } else if mob_kind.is_hostile() {
        cfg.monsters
    } else {
        cfg.animals
    };
    (blocks > 0).then_some(blocks)
}

/// Activation range in blocks for an entity, or `None` when it is always active
/// (Paper `ActivationRange.initializeEntityActivationState`).
fn activation_range(
    cfg: Option<&EntityActivationConfig>,
    kind: EntityKind,
    mob_kind: Option<MobKind>,
) -> Option<f64> {
    let cfg = cfg?;
    let blocks = match kind {
        EntityKind::Player
        | EntityKind::Projectile
        | EntityKind::FallingBlock
        | EntityKind::PrimedTnt
        | EntityKind::Vehicle => return None,
        EntityKind::Item => cfg.items,
        EntityKind::ExperienceOrb => cfg.misc,
        EntityKind::Mob => mob_activation_range(cfg, mob_kind?)?,
    };
    (blocks > 0).then_some(f64::from(blocks))
}

/// Chunks of one dimension whose entities must be re-evaluated this tick.
#[derive(Debug, Default)]
enum DirtyChunks {
    /// Nothing changed: only new / moved entities need a re-check.
    #[default]
    None,
    /// A player joined, left, or changed dimension: re-check everything.
    All,
    /// Players moved: re-check the chunks around their old and new positions.
    Around(HashSet<ChunkPos>),
}

impl DirtyChunks {
    fn mark_all(&mut self) {
        *self = Self::All;
    }

    fn mark_around(&mut self, position: Vec3, radius: i32) {
        if matches!(self, Self::All) {
            return;
        }
        let chunk = position.block_pos().chunk_pos();
        let set = match self {
            Self::Around(set) => set,
            _ => {
                *self = Self::Around(HashSet::new());
                match self {
                    Self::Around(set) => set,
                    _ => unreachable!(),
                }
            }
        };
        for cx in (chunk.x - radius)..=(chunk.x + radius) {
            for cz in (chunk.z - radius)..=(chunk.z + radius) {
                set.insert(ChunkPos::new(cx, cz));
            }
        }
    }

    fn contains(&self, chunk: ChunkPos) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Around(set) => set.contains(&chunk),
        }
    }
}

/// Largest chunk radius (around a moved player) that can still affect an entity's activation.
fn dirty_radius(cfg: &EntityActivationConfig) -> i32 {
    let max_range = cfg
        .monsters
        .max(cfg.animals)
        .max(cfg.raiders)
        .max(cfg.villagers)
        .max(cfg.water)
        .max(cfg.flying_monsters)
        .max(cfg.misc)
        .max(cfg.items);
    (f64::from(max_range) / 16.0).ceil() as i32 + 1
}

/// Recomputes `Entity::active` from player distances: an entity is active while at least
/// one player of its dimension is within its activation range, plus a short wake-up
/// immunity window afterwards so entities do not flap at the range boundary. Inactive
/// entities skip mob AI and item timers (including despawn aging).
///
/// Work is incremental: an entity is only re-evaluated when it is new, when it moved, or
/// when a player moved / joined / left near its chunk. Players are bucketed per chunk, so
/// a re-checked entity only looks at the buckets covering its activation range.
pub(in crate::server::level) fn update(
    entities: &mut EntityStore,
    dimensions: &HashMap<String, DimensionWorld>,
    previous: &mut HashMap<EntityId, (String, Vec3)>,
    now: u64,
) -> usize {
    let current: HashMap<EntityId, (String, Vec3)> = entities
        .query::<(&EntityIdentity, &Transform, &PlayerState)>()
        .iter()
        .filter(|(ident, _, player)| {
            !(player.game_mode == GameMode::Spectator
                && dimensions
                    .get(&ident.dimension)
                    .is_some_and(|d| d.entity_activation.ignore_spectators))
        })
        .map(|(ident, tf, _)| (ident.id, (ident.dimension.clone(), tf.position)))
        .collect();

    let mut index: HashMap<String, PlayerIndex> = HashMap::new();
    for (dim, position) in current.values() {
        index.entry(dim.clone()).or_default().insert(*position);
    }

    // Chunks whose entities can change state because a player appeared, vanished, or moved
    let mut dirty: HashMap<String, DirtyChunks> = HashMap::new();
    for (id, (dim, position)) in &current {
        match previous.get(id) {
            None => dirty.entry(dim.clone()).or_default().mark_all(),
            Some((prev_dim, prev_pos)) if prev_dim != dim => {
                dirty.entry(dim.clone()).or_default().mark_all();
                dirty.entry(prev_dim.clone()).or_default().mark_all();
            }
            Some((_, prev_pos)) if prev_pos != position => {
                let radius = dimensions
                    .get(dim)
                    .map(|d| dirty_radius(&d.entity_activation))
                    .unwrap_or(1);
                let entry = dirty.entry(dim.clone()).or_default();
                entry.mark_around(*prev_pos, radius);
                entry.mark_around(*position, radius);
            }
            _ => {}
        }
    }
    for (id, (prev_dim, _)) in previous.iter() {
        if !current.contains_key(id) {
            dirty.entry(prev_dim.clone()).or_default().mark_all();
        }
    }
    *previous = current;

    let mut count = 0;

    for (ident, tf, act, mob, combat, leash) in entities.query_mut::<(
        &EntityIdentity,
        &Transform,
        &mut ActivationState,
        Option<&MobCore>,
        Option<&MobCombatTarget>,
        Option<&Leashable>,
    )>() {
        count += 1;
        let range = activation_range(
            dimensions
                .get(&ident.dimension)
                .map(|d| &d.entity_activation),
            ident.kind,
            mob.map(|m| m.mob_kind),
        );
        let Some(range) = range else {
            act.active = true;
            continue;
        };

        // Paper ActivationRange: mobs leashed to a player stay active; mobs holding a
        // live combat target receive a 20-tick immunity window.
        let player_leashed = leash
            .and_then(|l| l.leashed_to)
            .is_some_and(|holder| previous.contains_key(&holder));
        let has_combat_target = combat.and_then(|c| c.target_entity).is_some();
        if player_leashed || has_combat_target {
            act.active = true;
            act.active_until_tick = act.active_until_tick.max(now + WAKE_UP_IMMUNITY_TICKS);
            act.dirty = false;
            continue;
        }

        let chunk = tf.position.block_pos().chunk_pos();
        let needs_check = act.dirty
                || tf.dirty
                // Immunity window expired: re-check whether a player is still in range
                || (act.active && act.active_until_tick <= now)
                || dirty
                    .get(&ident.dimension)
                    .is_some_and(|d| d.contains(chunk));
        if !needs_check {
            continue;
        }
        act.dirty = false;

        let within = index
            .get(&ident.dimension)
            .is_some_and(|players| players.within(tf.position, range));
        if within {
            act.active = true;
            act.active_until_tick = now + WAKE_UP_IMMUNITY_TICKS;
        } else {
            act.active = now < act.active_until_tick;
        }
    }
    count
}
