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

/// Per-phase snapshots, normally one dimension per actor. Store the name once per
/// group and keep candidates contiguous in ECS query order within that dimension.
pub(super) struct PlayerGroups<T>(Vec<(String, T)>);

impl<T> Default for PlayerGroups<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Default> PlayerGroups<T> {
    pub fn group_mut(&mut self, dim: &str) -> &mut T {
        if let Some(index) = self.0.iter().position(|(name, _)| name == dim) {
            return &mut self.0[index].1;
        }
        self.0.push((dim.to_owned(), T::default()));
        &mut self.0.last_mut().unwrap().1
    }

    pub fn get(&self, dim: &str) -> Option<&T> {
        self.0
            .iter()
            .find(|(name, _)| name == dim)
            .map(|(_, group)| group)
    }
}

#[cfg(test)]
mod tests {
    use super::{mob_ai::Perception, projectile::LivingTargets, survival};
    use crate::core::{BlockPos, Vec3};
    use crate::entity::{EntityId, EntityStore, GameMode, MobKind, PlayerBundle};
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
    fn head_disguise_only_reduces_detection_by_matching_species() {
        let mut entities = EntityStore::new();
        add_player(&mut entities, 1, DIM_OVERWORLD, 10., GameMode::Survival);
        entities.player_mut(1).unwrap().inventory.set(
            5,
            crate::entity::ItemStack::from_name("minecraft:skeleton_skull", 1).unwrap(),
        );
        let view = Perception::collect(&entities);
        let grid = view.players.get(DIM_OVERWORLD).unwrap();
        let detects = |kind| {
            grid.nearest(Vec3::ZERO, kind, |_, _, _| true)
                .attackable
                .is_some()
        };
        assert!(!detects(MobKind::Skeleton));
        assert!(detects(MobKind::WitherSkeleton));
        assert!(detects(MobKind::Creeper));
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
        let effects = survival::advance(&mut entities, 2, 0);
        assert_eq!(effects.players, 2);
        assert_eq!(
            (effects.overworld_players, effects.overworld_sleeping_ready),
            (1, 1)
        );
        assert_eq!(effects.sleeping_ids, [1]);
        assert_eq!(effects.starve_ids, [1]);
        assert_eq!(entities.living_mut(1).unwrap().health, health);
        assert!(survival::advance(&mut entities, 2, 0).starve_ids.is_empty());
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
        add_player(&mut entities, 6, DIM_THE_NETHER, 0., GameMode::Survival);
        entities.set_position(2, Vec3::ZERO);
        entities.set_position(3, Vec3::ZERO);
        // Earlier survival player is in the cell visited last.
        entities.set_position(1, Vec3::new(0.5, 0., 0.));
        entities.set_position(5, Vec3::ZERO);
        let view = Perception::collect(&entities);
        let grid = view.players.get(DIM_OVERWORLD).unwrap();
        let near = grid.nearest(Vec3::ZERO, MobKind::Skeleton, |_, _, _| true);
        assert_eq!(near.visible.unwrap().0, 2);
        assert_eq!(near.attackable.unwrap().0, 1);
        assert_eq!(
            grid.nearest(Vec3::new(-16.5, 0., 0.), MobKind::Skeleton, |_, _, _| true)
                .attackable
                .unwrap()
                .0,
            4
        );
        assert!(
            grid.nearest(Vec3::new(16.6, 0., 0.), MobKind::Skeleton, |_, _, _| true)
                .visible
                .is_none()
        );
        assert_eq!(
            view.players
                .get(DIM_THE_NETHER)
                .unwrap()
                .nearest(Vec3::ZERO, MobKind::Skeleton, |_, _, _| true)
                .attackable
                .unwrap()
                .0,
            6
        );
    }

    #[tokio::test]
    async fn pickup_ties_keep_query_order_and_isolate_dimensions() {
        use crate::entity::ItemStack;
        use crate::server::{ServerLevel, TickMetrics};
        use crate::world::{ChunkManager, SuperflatGenerator};
        use std::sync::{Arc, atomic::AtomicI32};

        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let (shutdown, _) = tokio::sync::watch::channel(false);
        let (mut level, _) = ServerLevel::new(
            chunks,
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(100)),
            shutdown,
        );
        for (id, dim) in [(4, DIM_THE_NETHER), (9, DIM_OVERWORLD), (3, DIM_OVERWORLD)] {
            add_player(&mut level.entities, id, dim, 0., GameMode::Survival);
        }
        let drop = ItemStack::from_name("minecraft:diamond", 3).unwrap();
        let item = level
            .spawn_item_entity(drop.clone(), Vec3::ZERO, 0)
            .unwrap();
        let orbs = level.spawn_experience_orbs(DIM_OVERWORLD, Vec3::ZERO, 3);
        level.tick_item_entities();
        for _ in 0..3 {
            level.tick_experience_orbs();
        }
        assert!(!level.has_entity(item));
        assert!(!level.has_entity(orbs[0]));
        for id in [4, 9, 3] {
            let (picked, xp) = level
                .with_player(id, |p| (p.inventory.slots().contains(&drop), p.total_xp))
                .unwrap();
            assert_eq!((picked, xp), if id == 9 { (true, 3) } else { (false, 0) });
        }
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
                Some(1),
                &[],
                DIM_OVERWORLD,
                &super::projectile::Trace::new(
                    Vec3::new(12., 1., 0.),
                    Vec3::new(18., 1., 0.),
                    crate::entity::ProjectileKind::Arrow,
                    0,
                ),
                |_| 0,
            )
            .map(|(id, _)| id)
        };
        assert_eq!(hit(&entities), Some(9));
        entities.despawn(9);
        assert_eq!(hit(&entities), Some(3));
    }
}
