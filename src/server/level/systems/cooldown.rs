use crate::core::{GameRegistries, GameplayTables, Identifier};
use crate::entity::{EntityId, EntityStore, ItemStack, PlayerData, PlayerState};
use crate::protocol::packets::{encode_cooldown, ids};

use super::super::{OutboundPacket, ServerLevel};

/// `ItemCooldowns.getCooldownGroup`: component override or the item registry key.
pub(in crate::server::level) fn cooldown_group(stack: &ItemStack) -> Identifier {
    let tables = GameplayTables::global();
    let name = tables
        .item_cooldown_group_override(stack.item_id)
        .map(ToOwned::to_owned)
        .or_else(|| {
            GameRegistries::global()
                .items
                .get_key_by_id(stack.item_id)
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| "minecraft:air".to_owned());
    Identifier::parse(&name).unwrap_or_else(|_| Identifier::parse("minecraft:air").unwrap())
}

pub(in crate::server::level) fn is_item_on_cooldown(
    player: &PlayerData,
    stack: &ItemStack,
) -> bool {
    if stack.is_empty() {
        return false;
    }
    let group = cooldown_group(stack).to_string();
    player
        .item_cooldowns
        .iter()
        .any(|(existing, remaining)| *existing == group && *remaining > 0)
}

impl ServerLevel {
    pub(in crate::server::level) fn add_item_cooldown(
        &mut self,
        entity_id: EntityId,
        stack: &ItemStack,
        ticks: u32,
    ) {
        if stack.is_empty() || ticks == 0 {
            return;
        }
        let group = cooldown_group(stack);
        let group_name = group.to_string();
        {
            let Some(player) = self.entities.player_mut(entity_id) else {
                return;
            };
            player.item_cooldowns.retain(|(g, _)| *g != group_name);
            player.item_cooldowns.push((group_name, ticks));
        }
        self.send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_COOLDOWN, encode_cooldown(&group, ticks as i32)),
        );
    }

    pub(in crate::server::level) fn add_item_use_cooldown(
        &mut self,
        entity_id: EntityId,
        stack: &ItemStack,
    ) {
        let ticks = GameplayTables::global().item_use_cooldown_ticks(stack.item_id);
        self.add_item_cooldown(entity_id, stack, ticks);
    }
}

pub(in crate::server::level) fn tick_cooldowns(entities: &mut EntityStore) -> usize {
    let mut count = 0;
    for living in entities.query_mut::<&mut crate::entity::LivingStats>() {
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

    #[test]
    fn item_cooldown_groups_follow_vanilla_defaults() {
        use crate::entity::PlayerBundle;
        let pearl = ItemStack::from_name("minecraft:ender_pearl", 1).unwrap();
        assert_eq!(cooldown_group(&pearl).to_string(), "minecraft:ender_pearl");
        let mut entities = EntityStore::new();
        let uuid = Uuid::from_u128(1);
        entities.spawn_bundle(
            1,
            uuid,
            PlayerBundle::new(
                1,
                uuid,
                "Test".into(),
                vec![],
                DIM_OVERWORLD.into(),
                Vec3::ZERO,
                2,
            ),
        );
        {
            let player = entities.player(1).unwrap();
            assert!(!is_item_on_cooldown(&player.0, &pearl));
        }
        entities
            .player_mut(1)
            .unwrap()
            .item_cooldowns
            .push(("minecraft:ender_pearl".into(), 20));
        let player = entities.player(1).unwrap();
        assert!(is_item_on_cooldown(&player.0, &pearl));
    }
}
