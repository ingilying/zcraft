//! Synchronous simulation steps driven by ServerLevel in tick order.
pub(super) mod mining;

use crate::entity::{EntityStore, LivingStats, PlayerState};

pub(super) fn tick_cooldowns(entities: &mut EntityStore) -> usize {
    let mut count = 0;
    for living in entities.query_mut::<&mut LivingStats>() {
        count += 1;
        living.invulnerable_ticks = living.invulnerable_ticks.saturating_sub(1);
    }
    for player in entities.query_mut::<&mut PlayerState>() {
        player.portal_cooldown = player.portal_cooldown.saturating_sub(1);
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Vec3;
    use crate::entity::{MobKind, PlayerBundle, build_mob_entity};
    use crate::world::DIM_OVERWORLD;
    use uuid::Uuid;

    #[test]
    fn cooldowns_decrement_once_and_saturate() {
        let mut entities = EntityStore::new();
        let player = Uuid::from_u128(1);
        let pig = Uuid::from_u128(2);
        entities.spawn_bundle(
            1,
            player,
            PlayerBundle::new(
                1,
                player,
                "Miner".into(),
                vec![],
                DIM_OVERWORLD.into(),
                Vec3::ZERO,
                2,
            ),
        );
        entities.with_spawn_builder(2, pig, |builder| {
            build_mob_entity(
                builder,
                2,
                pig,
                DIM_OVERWORLD.into(),
                MobKind::Pig,
                Vec3::ZERO,
            );
        });
        entities.player_mut(1).unwrap().portal_cooldown = 2;
        entities.living_mut(1).unwrap().invulnerable_ticks = 0;
        entities.living_mut(2).unwrap().invulnerable_ticks = 2;
        for expected in [1, 0, 0] {
            tick_cooldowns(&mut entities);
            assert_eq!(entities.player(1).unwrap().portal_cooldown as u64, expected);
            assert_eq!(entities.living(1).unwrap().invulnerable_ticks, 0);
            assert_eq!(
                entities.living(2).unwrap().invulnerable_ticks as u64,
                expected
            );
        }
    }
}
