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
            && name.to_string().starts_with("minecraft:golden_")
        {
            return true;
        }
    }
    false
}

type MobGrid = HashMap<(i32, i32), Vec<(usize, hecs::Entity)>>;

pub(in crate::server::level) struct Perception {
    pub survival_players: Vec<(EntityId, String, Vec3, bool)>,
    pub survival_grid: HashMap<(i32, i32), Vec<usize>>,
    pub visible_players: Vec<(EntityId, String, Vec3)>,
    pub visible_grid: HashMap<(i32, i32), Vec<usize>>,
    pub active_mobs: Vec<(EntityId, hecs::Entity)>,
    pub villagers_grid: MobGrid,
    pub golems_grid: MobGrid,
    pub piglins_grid: MobGrid,
    pub hostile_grid: MobGrid,
}

impl Perception {
    pub(in crate::server::level) fn collect(entities: &EntityStore) -> Self {
        let mut survival_players: Vec<(EntityId, String, Vec3, bool)> = Vec::new();
        let mut survival_grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        // Living non-spectator players (including Creative) for Tempt/Panic goals.
        let mut visible_players: Vec<(EntityId, String, Vec3)> = Vec::new();
        let mut visible_grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();

        for (ident, tf, living, player) in entities
            .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
            .iter()
        {
            if living.dead || player.game_mode == GameMode::Spectator {
                continue;
            }
            let cell = spatial_cell(tf.position);
            let vis_idx = visible_players.len();
            visible_players.push((ident.id, ident.dimension.clone(), tf.position));
            visible_grid.entry(cell).or_default().push(vis_idx);

            if matches!(player.game_mode, GameMode::Survival | GameMode::Adventure) {
                let surv_idx = survival_players.len();
                survival_players.push((
                    ident.id,
                    ident.dimension.clone(),
                    tf.position,
                    player_wearing_gold_armor_data(player),
                ));
                survival_grid.entry(cell).or_default().push(surv_idx);
            }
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
            survival_players,
            survival_grid,
            visible_players,
            visible_grid,
            active_mobs,
            villagers_grid,
            golems_grid,
            piglins_grid,
            hostile_grid,
        }
    }
}
