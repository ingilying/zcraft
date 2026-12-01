//! Declarative `bevy_ecs` system for block digging/placing, item use,
//! hotbar selection, creative slots, containers (Chest, Crafting Table, Furnace),
//! and player inventory clicks.
mod blocks;
mod containers;
mod items;

pub(crate) use containers::sync_container_viewers;

use crate::game::{
    InventoryClick, ItemStack,
    components::{
        Health, Hunger, MovementState, NetworkEntityId, PlayerActivity, PlayerContainer,
        PlayerInventory, PlayerMarker, PlayerProfile, PlayerViewState, Position, Rotation,
        player_eye_position,
    },
    events::SpawnDropMsg,
    resources::{
        ChestViewers, DirtyInventories, EntityRegistry, OutputQueue, TickClock, VoxelWorld,
    },
};
use crate::world::BlockPos;
use bevy_ecs::{
    prelude::{Entity, MessageWriter, Query, Res, ResMut, With, World},
    query::QueryData,
    system::SystemParam,
};
use uuid::Uuid;

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct InteractingPlayer {
    pub(super) net_id: &'static NetworkEntityId,
    pub(super) profile: &'static mut PlayerProfile,
    pub(super) pos: &'static Position,
    pub(super) rot: &'static Rotation,
    pub(super) movement: &'static MovementState,
    pub(super) health: &'static Health,
    pub(super) hunger: &'static mut Hunger,
    pub(super) activity: &'static mut PlayerActivity,
    pub(super) inv: &'static mut PlayerInventory,
    pub(super) container: &'static mut PlayerContainer,
    pub(super) view: &'static PlayerViewState,
}

/// Bundled declarative ECS parameters shared across block-dig/place and container handlers.
#[derive(SystemParam)]
pub(crate) struct InteractionCtx<'w, 's> {
    pub(super) clock: Res<'w, TickClock>,
    pub(super) world: Res<'w, VoxelWorld>,
    pub(super) registry: Res<'w, EntityRegistry>,
    pub(super) viewers: ResMut<'w, ChestViewers>,
    pub(super) players: Query<'w, 's, InteractingPlayer, With<PlayerMarker>>,
    pub(super) drops: MessageWriter<'w, SpawnDropMsg>,
    pub(super) dirty_inventories: ResMut<'w, DirtyInventories>,
    pub(super) out: ResMut<'w, OutputQueue>,
}

impl InteractionCtx<'_, '_> {
    pub(super) fn player_entity(&self, uuid: Uuid) -> Option<Entity> {
        self.registry.players.get(&uuid).copied()
    }

    pub(super) fn emit_inventory_if_can_interact(&mut self, uuid: Uuid, entity: Entity) {
        let Ok(p) = self.players.get(entity) else {
            return;
        };
        if !p.profile.can_interact() {
            return;
        }
        self.dirty_inventories.mark(uuid);
    }

    pub(super) fn throw_from_player(&mut self, entity: Entity, stack: ItemStack) {
        let Ok(p) = self.players.get(entity) else {
            return;
        };
        let eye = player_eye_position(*p.pos);
        let yaw_rad = f64::from(p.rot.yaw).to_radians();
        let pitch_rad = f64::from(p.rot.pitch).to_radians();
        let vx = -yaw_rad.sin() * pitch_rad.cos() * 0.3;
        let vy = -pitch_rad.sin() * 0.3 + 0.1;
        let vz = yaw_rad.cos() * pitch_rad.cos() * 0.3;
        self.drops
            .write(SpawnDropMsg::with_velocity(eye, [vx, vy, vz], stack, 40));
    }
}

pub(crate) fn apply_dig(
    ctx: &mut InteractionCtx,
    uuid: Uuid,
    action: i32,
    pos: BlockPos,
    face: u8,
    sequence: i32,
) {
    let tick = ctx.clock.tick;
    blocks::handle_dig(ctx, uuid, action, pos, face, sequence, tick);
}

/// Run vanilla 3-stage block/item interaction (`use_item_on` -> `use_without_item` -> `item.use_on`)
/// directly on `&mut World` (`ServerLevel`). Returns `true` if handled/failed (no block placement fallback).
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_use_block_or_item_on(
    world: &mut World,
    uuid: Uuid,
    pos: BlockPos,
    face: i32,
    hand: i32,
    hit: [f32; 3],
    sequence: i32,
) -> bool {
    blocks::try_use_block_or_item_on(world, uuid, pos, face, hand, hit, sequence)
}

pub(crate) fn apply_place_block(
    ctx: &mut InteractionCtx,
    uuid: Uuid,
    pos: BlockPos,
    face: i32,
    hand: i32,
    hit: [f32; 3],
    sequence: i32,
) {
    blocks::handle_place_block(ctx, uuid, pos, face, hand, hit, sequence);
}

pub(crate) fn apply_use_item(world: &mut World, uuid: Uuid, hand: i32, sequence: i32) {
    items::handle_use_item(world, uuid, hand, sequence);
}

pub(crate) fn apply_select_slot(ctx: &mut InteractionCtx, uuid: Uuid, slot: u8) {
    items::handle_select_slot(ctx, uuid, slot);
}

pub(crate) fn apply_creative_slot(
    ctx: &mut InteractionCtx,
    uuid: Uuid,
    slot: i16,
    item: Option<Option<ItemStack>>,
) {
    items::handle_creative_slot(ctx, uuid, slot, item);
}

pub(crate) fn apply_inventory_click(
    ctx: &mut InteractionCtx,
    uuid: Uuid,
    window: u8,
    state_id: i32,
    click: InventoryClick,
) {
    containers::handle_inventory_click(ctx, uuid, window, state_id, click);
}

pub(crate) fn apply_close_window(ctx: &mut InteractionCtx, uuid: Uuid, window_id: u8) {
    containers::handle_close_window(ctx, uuid, window_id);
}
