//! Synchronous simulation steps driven by ServerLevel in tick order.
pub(super) mod activation;
pub(super) mod cooldown;
pub(super) mod item_use;
pub(super) mod mining;
pub(super) mod mob_ai;
pub(super) mod movement;
pub(super) mod projectile;
pub(super) mod replication;
pub(super) mod survival;

#[cfg(test)]
mod tests {
    use super::{mob_ai::Perception, projectile::LivingTargets, survival};
    use crate::core::{BlockPos, Vec3};
    use crate::entity::{EntityId, EntityStore, GameMode, PlayerBundle};
    use crate::world::{DIM_OVERWORLD, DIM_THE_NETHER};
    use uuid::Uuid;

    fn add_player(entities: &mut EntityStore, id: EntityId, dim: &str, x: f64, mode: GameMode) {
        let uuid = Uuid::from_u128(id as u128);
        let mut player = PlayerBundle::new(
            id,
            uuid,
            id.to_string(),
            vec![],
            dim.into(),
            Vec3::new(x, 0., 0.),
            2,
        );
        player.player.game_mode = mode;
        entities.spawn_bundle(id, uuid, player);
    }

    #[test]
    fn survival_defers_damage_and_counts_only_overworld_sleepers() {
        let mut entities = EntityStore::new();
        add_player(&mut entities, 1, DIM_OVERWORLD, 0., GameMode::Survival);
        add_player(&mut entities, 2, DIM_THE_NETHER, 0., GameMode::Survival);
        let p = entities.player_mut(1).unwrap();
        p.sleeping_pos = Some(BlockPos::new(0, 0, 0));
        p.sleep_ticks = 99;
        p.starve_timer = 79;
        let living = entities.living_mut(1).unwrap();
        living.food = 0;
        let health = living.health;
        let effects = survival::advance(&mut entities);
        assert_eq!(effects.players, 2);
        assert_eq!(
            (effects.overworld_players, effects.overworld_sleeping_ready),
            (1, 1)
        );
        assert_eq!(effects.sleeping_ids, [1]);
        assert_eq!(effects.starve_ids, [1]);
        assert_eq!(entities.living_mut(1).unwrap().health, health);
        assert!(survival::advance(&mut entities).starve_ids.is_empty());
    }

    #[test]
    fn perception_separates_visible_players_from_attack_targets() {
        let mut entities = EntityStore::new();
        for (id, mode) in [
            (1, GameMode::Survival),
            (2, GameMode::Creative),
            (3, GameMode::Spectator),
            (4, GameMode::Adventure),
            (5, GameMode::Survival),
        ] {
            add_player(&mut entities, id, DIM_OVERWORLD, -0.5, mode);
        }
        entities.living_mut(5).unwrap().dead = true;
        let view = Perception::collect(&entities);
        let visible: Vec<_> = view.visible_grid[&(-1, 0)]
            .iter()
            .map(|&i| view.visible_players[i].0)
            .collect();
        let targets: Vec<_> = view.survival_grid[&(-1, 0)]
            .iter()
            .map(|&i| view.survival_players[i].0)
            .collect();
        assert_eq!(visible, [1, 2, 4]);
        assert_eq!(targets, [1, 4]);
    }

    #[test]
    fn projectile_ties_keep_query_order_across_chunk_boundary() {
        let mut entities = EntityStore::new();
        add_player(&mut entities, 1, DIM_OVERWORLD, 13., GameMode::Survival);
        add_player(&mut entities, 2, DIM_THE_NETHER, 14., GameMode::Survival);
        for id in [9, 3] {
            add_player(&mut entities, id, DIM_OVERWORLD, 16., GameMode::Survival);
        }
        let grid = LivingTargets::collect(&entities);
        let hit = |entities: &EntityStore| {
            grid.closest_hit(
                entities,
                10,
                Some(1),
                DIM_OVERWORLD,
                Vec3::new(12., 1., 0.),
                Vec3::new(18., 1., 0.),
            )
            .map(|(id, _)| id)
        };
        assert_eq!(hit(&entities), Some(9));
        entities.despawn(9);
        assert_eq!(hit(&entities), Some(3));
    }
}
