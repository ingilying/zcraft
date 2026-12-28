//! Actor-side transitions for short-lived ECS action components.
use super::{
    LevelAction, OutboundPacket, ServerLevel,
    systems::item_use::{self, Release},
};
use crate::entity::{
    EntityId, GameMode, ItemStack, LivingStats, MiningSession, PlayerState, UsingItem,
};
use crate::protocol::entity_data::{DATA_LIVING_FLAGS, EntityDataValue, encode_set_entity_data};
use crate::protocol::packets::ids;

impl ServerLevel {
    pub(super) fn can_act(&self, id: EntityId) -> bool {
        self.entities
            .query_one::<(&LivingStats, &PlayerState)>(id)
            .get()
            .is_ok_and(|(living, player)| item_use::eligible(living, player))
    }

    /// A later packet in this batch may put the same item back. Check each edit separately.
    pub(super) fn action_stack_before_edit(
        &self,
        action: &LevelAction,
    ) -> Option<(EntityId, usize, ItemStack)> {
        match action {
            LevelAction::PlayerSetCreativeSlot { .. }
            | LevelAction::PlayerContainerClick { .. }
            | LevelAction::PlayerDropItem { .. }
            | LevelAction::PlayerPlaceRecipe { .. }
            | LevelAction::PlayerContainerButtonClick { .. }
            | LevelAction::PlayerContainerClose { .. }
            | LevelAction::PlayerAttack { .. }
            | LevelAction::PlayerInteract { .. }
            | LevelAction::PlayerUseItemOn { .. }
            | LevelAction::PlayerPlaceBlock { .. }
            | LevelAction::PlayerSelectTrade { .. }
            | LevelAction::PlayerCommand { .. } => {}
            _ => return None,
        }
        let id = action.entity_id();
        let player = self.entities.player(id)?;
        let slot = if let Some(using) = self.entities.get_comp::<UsingItem>(id) {
            using.slot
        } else {
            self.entities.get_comp::<MiningSession>(id)?;
            player.inventory.selected_slot_index()
        };
        Some((id, slot, player.inventory.get(slot).clone()))
    }

    /// Cancellation never runs release effects.
    pub(in crate::server) fn cancel_player_actions(&mut self, id: EntityId) {
        self.cancel_mining(id);
        self.take_item_use(id);
    }

    pub(super) fn cancel_mining(&mut self, id: EntityId) {
        if let Some(session) = self.take_mining(id) {
            self.broadcast_destruction(&self.entity_dimension(id), session.pos, id, 255);
        }
    }

    // The mining tick queues crack resets together before committing world changes.
    pub(super) fn take_mining(&mut self, id: EntityId) -> Option<MiningSession> {
        self.entities.remove_one::<MiningSession>(id)
    }

    pub(super) fn begin_mining(&mut self, id: EntityId, session: MiningSession) {
        let (pos, stage) = (session.pos, session.last_stage);
        if self.entities.insert_one(id, session) {
            self.broadcast_destruction(&self.entity_dimension(id), pos, id, stage);
        }
    }

    pub(super) fn begin_item_use(&mut self, id: EntityId, session: UsingItem) {
        if self.item_use(id).is_some_and(|old| {
            old.hand == session.hand && old.slot == session.slot && old.item_id == session.item_id
        }) {
            return;
        }
        self.cancel_player_actions(id);
        let flags = session.living_flags();
        if self.entities.insert_one(id, session) {
            self.sync_use_flags(id, flags);
        }
    }

    pub(super) fn take_item_use(&mut self, id: EntityId) -> Option<UsingItem> {
        let session = self.entities.remove_one::<UsingItem>(id)?;
        self.sync_use_flags(id, 0);
        Some(session)
    }

    pub(super) fn handle_release_use(&mut self, entity_id: EntityId) {
        let Some(using) = self.take_item_use(entity_id) else {
            return;
        };
        if !self.can_act(entity_id)
            || self.with_player(entity_id, |p| using.matches(p)) != Some(true)
        {
            return;
        }
        match item_use::release(&using) {
            Release::Cancel => (),
            Release::ShootBow(charge) => self.fire_bow_arrow(entity_id, charge, using.hand),
            Release::LoadCrossbow => {
                // Mark crossbow as loaded so next right-click fires it immediately.
                if let Some(p) = self.entities.player_mut(entity_id) {
                    let mut xbow = p.inventory.get(using.slot).clone();
                    let mut custom = xbow.components().custom_data.clone().unwrap_or_default();
                    custom.insert("charged", crate::nbt::NbtTag::Byte(1));
                    xbow.components_mut().custom_data = Some(custom);
                    p.inventory.set(using.slot, xbow);
                }
                self.sync_inventory(entity_id);
            }
            Release::ThrowTrident => {
                let has_loyalty = self
                    .with_player(entity_id, |p| {
                        crate::entity::mining::enchantment_level(
                            p.inventory.get(using.slot),
                            "minecraft:loyalty",
                        )
                        .unwrap_or(0)
                            > 0
                    })
                    .unwrap_or(false);
                self.spawn_projectile(
                    Some(entity_id),
                    crate::entity::ProjectileKind::Trident,
                    2.5,
                    8.0,
                    None,
                );
                // Without loyalty, survival players consume the thrown trident.
                if !has_loyalty
                    && let Some(p) = self.entities.player_mut(entity_id)
                    && p.game_mode == GameMode::Survival
                {
                    let mut st = p.inventory.get(using.slot).clone();
                    st.split(1);
                    p.inventory.set(using.slot, st);
                    self.sync_inventory(entity_id);
                }
            }
        }
    }

    fn sync_use_flags(&self, id: EntityId, flags: u8) {
        if let Ok(body) =
            encode_set_entity_data(id, &[(DATA_LIVING_FLAGS, EntityDataValue::Byte(flags))])
        {
            self.broadcast_to_observers(
                &self.entity_dimension(id),
                id,
                true,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
            );
        }
    }
}
