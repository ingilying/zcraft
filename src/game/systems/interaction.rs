//! Declarative `bevy_ecs` system for block digging/placing, item use,
//! hotbar selection, creative slots, containers (Chest, Crafting Table, Furnace),
//! and player inventory clicks.
mod blocks;
mod containers;
mod items;

use crate::game::{
    Hand, InventoryClick, ItemStack, UseContext,
    components::{
        EnvironmentState, Experience, Health, Hunger, MovementState, NetworkEntityId,
        PlayerActivity, PlayerContainer, PlayerInventory, PlayerMarker, PlayerProfile,
        PlayerViewState, Position, Rotation, player_eye_position,
    },
    events::SpawnDropMsg,
    io::GameOutput,
    resources::{
        ChestViewers, DirtyInventories, EntityRegistry, OutputQueue, TickClock, VoxelWorld,
    },
};
use crate::world::BlockPos;
use bevy_ecs::{
    prelude::{Entity, MessageWriter, Query, Res, ResMut, With},
    query::QueryData,
    system::SystemParam,
};
use uuid::Uuid;

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct InteractingPlayer {
    pub(super) net_id: &'static NetworkEntityId,
    pub(super) profile: &'static mut PlayerProfile,
    pub(super) pos: &'static mut Position,
    pub(super) rot: &'static Rotation,
    pub(super) movement: &'static mut MovementState,
    pub(super) health: &'static mut Health,
    pub(super) hunger: &'static mut Hunger,
    pub(super) env: &'static mut EnvironmentState,
    pub(super) xp: &'static mut Experience,
    pub(super) activity: &'static mut PlayerActivity,
    pub(super) inv: &'static mut PlayerInventory,
    pub(super) container: &'static mut PlayerContainer,
    pub(super) view: &'static PlayerViewState,
}

/// Bundled declarative ECS parameters shared across all player interaction handlers.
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

    pub(super) fn emit_equipment(&mut self, uuid: Uuid, entity: Entity) {
        let Ok(p) = self.players.get(entity) else {
            return;
        };
        self.out.push(GameOutput::PlayerEquipmentChanged {
            uuid,
            entity_id: p.net_id.0,
            main_hand: p.inv.0.hand(Hand::Main),
            off_hand: p.inv.0.hand(Hand::Off),
            armor: p.inv.0.armor_equipment(),
        });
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

    /// Execute a `BlockBehavior` / `ItemBehavior` callback with direct mutable
    /// access to the world, acting player ECS components, containers, drops, and outputs.
    pub(super) fn with_use_context<R>(
        &mut self,
        uuid: Uuid,
        entity: Entity,
        f: impl FnOnce(&mut UseContext<'_>) -> R,
    ) -> Option<R> {
        let world = self.world.0.clone();
        let tick = self.clock.tick;
        let Ok(mut p) = self.players.get_mut(entity) else {
            return None;
        };
        let mut drop_sink = |msg: SpawnDropMsg| {
            self.drops.write(msg);
        };
        let mut use_ctx = UseContext::new(
            &world,
            uuid,
            p.net_id.0,
            &mut p.profile,
            &mut p.pos,
            *p.rot,
            &mut p.movement,
            &mut p.health,
            &mut p.hunger,
            &mut p.env,
            &mut p.xp,
            &mut p.activity,
            &mut p.inv.0,
            &mut p.container,
            &mut self.viewers,
            &mut self.dirty_inventories,
            &mut self.out,
            &mut drop_sink,
            tick,
        );
        Some(f(&mut use_ctx))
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

pub(crate) fn apply_place(
    ctx: &mut InteractionCtx,
    uuid: Uuid,
    pos: BlockPos,
    face: i32,
    hand: i32,
    hit: [f32; 3],
    sequence: i32,
) {
    blocks::handle_place(ctx, uuid, pos, face, hand, hit, sequence);
}

pub(crate) fn apply_use_item(ctx: &mut InteractionCtx, uuid: Uuid, hand: i32, sequence: i32) {
    items::handle_use_item(ctx, uuid, hand, sequence);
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
