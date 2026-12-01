//! Item usage, hotbar slot selection, and creative inventory slot updates.
use super::InteractionCtx;
use crate::{
    game::{
        Hand, ItemStack, ServerLevel,
        components::PlayerInventory,
        resources::{EntityRegistry, OutputQueue},
    },
    protocol::packets::play_blocks::SetInventorySlot,
};
use bevy_ecs::prelude::World;
use uuid::Uuid;

pub(super) fn handle_use_item(world: &mut World, uuid: Uuid, hand: i32, sequence: i32) {
    let Some(&entity) = world.resource::<EntityRegistry>().players.get(&uuid) else {
        return;
    };
    if let Some(hand) = Hand::from_wire(hand)
        && let Some(stack) = world
            .get::<PlayerInventory>(entity)
            .and_then(|inv| inv.0.hand(hand))
    {
        let _ = crate::game::item_behavior(stack.item).use_item(
            &mut ServerLevel(world),
            entity,
            hand,
            stack,
        );
    }
    world.resource_mut::<OutputQueue>().block_ack(uuid, sequence);
}

pub(super) fn handle_select_slot(ctx: &mut InteractionCtx, uuid: Uuid, slot: u8) {
    let Some(entity) = ctx.player_entity(uuid) else {
        return;
    };
    if let Ok(mut p) = ctx.players.get_mut(entity) {
        p.activity.eating = None;
        p.inv.0.select(slot);
    }
}

pub(super) fn handle_creative_slot(
    ctx: &mut InteractionCtx,
    uuid: Uuid,
    slot: i16,
    item: Option<Option<ItemStack>>,
) {
    let Some(entity) = ctx.player_entity(uuid) else {
        return;
    };
    let Ok(mut p) = ctx.players.get_mut(entity) else {
        return;
    };
    if !p.profile.is_creative() {
        return;
    }
    if let Some(supported) = item {
        p.inv.0.set_creative(slot, supported);
    }
    let Ok(slot_idx) = usize::try_from(slot) else {
        return;
    };
    if let Some(&slot_item) = p.inv.0.slots().get(slot_idx) {
        let state_id = p.inv.0.state_id();
        ctx.out.send_to(
            uuid,
            SetInventorySlot {
                state_id,
                slot,
                item: slot_item,
            },
        );
    }
}
