//! Per-tick target candidates. Resolve handles against live components during goal selection.
use crate::core::{GameRegistries, Vec3};
use crate::entity::{
    ActivationState, EntityId, EntityIdentity, EntityKind, EntityStore, GameMode, LivingStats,
    MobCore, MobKind, PlayerState, Transform,
};
use std::collections::HashMap;

#[inline]
pub(in crate::server::level) fn spatial_cell(pos: Vec3) -> (i32, i32) {
    ((pos.x.floor() as i32) >> 5, (pos.z.floor() as i32) >> 5)
}

pub(in crate::server::level) fn player_wearing_gold_armor_data(
    player: &crate::entity::PlayerData,
) -> bool {
    let regs = GameRegistries::global();
    for slot in 5..=8 {
        let stack = player.inventory.get(slot);
        if !stack.is_empty()
            && let Some(name) = regs.items.get_key_by_id(stack.item_id)
            && name.namespace() == "minecraft"
            && name.path().starts_with("golden_")
        {
            return true;
        }
    }
    false
}

type MobGrid = HashMap<(i32, i32), Vec<(usize, hecs::Entity)>>;

#[derive(Clone, Copy)]
struct PlayerCandidate {
    position: Vec3,
    sequence: usize,
    id: EntityId,
    attackable: bool,
    gold: bool,
}

#[derive(Default)]
pub(in crate::server::level) struct PlayerGrid {
    cells: HashMap<(i32, i32), Vec<PlayerCandidate>>,
}

#[derive(Default)]
pub(in crate::server::level) struct NearestPlayers {
    pub visible: Option<(EntityId, Vec3)>,
    pub attackable: Option<(EntityId, Vec3, bool)>,
}

impl PlayerGrid {
    // Both selections share the same position and distance. Cell traversal order
    // must not break ties differently from the original player query.
    pub fn nearest(&self, pos: Vec3) -> NearestPlayers {
        // The player snapshot is stationary. Include a one-block margin for
        // floating-point rounding at the exact 16-block range boundary.
        fn cells(axis: f64) -> std::ops::RangeInclusive<i32> {
            let block = axis.floor() as i32;
            (block.saturating_sub(17) >> 5)..=(block.saturating_add(17) >> 5)
        }
        let mut visible = None;
        let mut attackable = None;
        for nx in cells(pos.x) {
            for nz in cells(pos.z) {
                let Some(players) = self.cells.get(&(nx, nz)) else {
                    continue;
                };
                for player in players {
                    let d2 = player.position.distance_squared(pos);
                    if d2 <= 256.0 {
                        let closer = |(distance, other): (f64, &PlayerCandidate)| {
                            d2.total_cmp(&distance)
                                .then_with(|| player.sequence.cmp(&other.sequence))
                                .is_lt()
                        };
                        let closest = visible.is_none_or(closer);
                        if closest {
                            visible = Some((d2, player));
                        }
                        if player.attackable && (closest || attackable.is_none_or(closer)) {
                            attackable = Some((d2, player));
                        }
                    }
                }
            }
        }
        NearestPlayers {
            visible: visible.map(|(_, p)| (p.id, p.position)),
            attackable: attackable.map(|(_, p)| (p.id, p.position, p.gold)),
        }
    }
}

pub(in crate::server::level) struct Perception {
    pub players: super::PlayerGroups<PlayerGrid>,
    pub active_mobs: Vec<(EntityId, hecs::Entity)>,
    pub villagers_grid: MobGrid,
    pub golems_grid: MobGrid,
    pub piglins_grid: MobGrid,
    pub hostile_grid: MobGrid,
}

impl Perception {
    pub(in crate::server::level) fn collect(entities: &EntityStore) -> Self {
        let mut players = super::PlayerGroups::<PlayerGrid>::default();
        for (sequence, (ident, tf, living, player)) in entities
            .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
            .iter()
            .enumerate()
        {
            if living.dead || player.game_mode == GameMode::Spectator {
                continue;
            }
            let attackable = matches!(player.game_mode, GameMode::Survival | GameMode::Adventure);
            players
                .group_mut(&ident.dimension)
                .cells
                .entry(spatial_cell(tf.position))
                .or_default()
                .push(PlayerCandidate {
                    position: tf.position,
                    sequence,
                    id: ident.id,
                    attackable,
                    gold: attackable && player_wearing_gold_armor_data(player),
                });
        }

        // Species and entity handles are stable until deferred effects run. Spatial 32x32-block
        // cells (searched over 3x3 = >=32 blocks) cover the 16-block target range even after
        // intra-tick strolls while querying live transforms and preserving query-order ties.
        let mut active_mobs: Vec<(EntityId, hecs::Entity)> = Vec::new();
        let mut villagers_grid: MobGrid = HashMap::new();
        let mut golems_grid: MobGrid = HashMap::new();
        let mut piglins_grid: MobGrid = HashMap::new();
        let mut has_active_golem = false;
        for (seq, (handle, ident, tf, act, living, core)) in entities
            .query::<(
                hecs::Entity,
                &EntityIdentity,
                &Transform,
                &ActivationState,
                &LivingStats,
                &MobCore,
            )>()
            .iter()
            .enumerate()
        {
            if ident.kind == EntityKind::Mob && act.active {
                active_mobs.push((ident.id, handle));
                if core.mob_kind == MobKind::IronGolem {
                    has_active_golem = true;
                }
            }
            if !living.dead {
                match core.mob_kind {
                    MobKind::Villager => {
                        villagers_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    MobKind::IronGolem => {
                        golems_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    MobKind::Piglin => {
                        piglins_grid
                            .entry(spatial_cell(tf.position))
                            .or_default()
                            .push((seq, handle));
                    }
                    _ => {}
                }
            }
        }
        let hostile_grid: MobGrid = if has_active_golem {
            let mut grid: MobGrid = HashMap::new();
            for (seq, (handle, tf, living, core)) in entities
                .query::<(hecs::Entity, &Transform, &LivingStats, &MobCore)>()
                .iter()
                .enumerate()
            {
                if !living.dead
                    && core.mob_kind.is_hostile()
                    && !matches!(core.mob_kind, MobKind::Creeper | MobKind::Ghast)
                {
                    grid.entry(spatial_cell(tf.position))
                        .or_default()
                        .push((seq, handle));
                }
            }
            grid
        } else {
            HashMap::new()
        };

        Self {
            players,
            active_mobs,
            villagers_grid,
            golems_grid,
            piglins_grid,
            hostile_grid,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_grid_matches_linear_search_across_cell_boundaries() {
        let mut grid = PlayerGrid::default();
        let mut players = Vec::new();
        for (sequence, x) in [32.0, -32.0, -0.0000000000000001, 0.0, 64.0]
            .into_iter()
            .enumerate()
        {
            let player = PlayerCandidate {
                position: Vec3::new(x, 0., -32.),
                sequence,
                id: sequence as EntityId,
                attackable: sequence % 2 == 0,
                gold: sequence == 2,
            };
            grid.cells
                .entry(spatial_cell(player.position))
                .or_default()
                .push(player);
            players.push(player);
        }
        for x in -100..=164 {
            for z in [-48., -32.5, -32., -31.5, -16.] {
                let pos = Vec3::new(f64::from(x) * 0.5, 0., z);
                let nearest = grid.nearest(pos);
                let linear = |combat: bool| {
                    players
                        .iter()
                        .filter(|p| !combat || p.attackable)
                        .filter(|p| p.position.distance_squared(pos) <= 256.0)
                        .min_by(|a, b| {
                            a.position
                                .distance_squared(pos)
                                .total_cmp(&b.position.distance_squared(pos))
                        })
                };
                assert_eq!(nearest.visible, linear(false).map(|p| (p.id, p.position)));
                assert_eq!(
                    nearest.attackable,
                    linear(true).map(|p| (p.id, p.position, p.gold))
                );
            }
        }
    }
}
