//! Container window lifecycle, multi-viewer sync, and inventory/container clicks.
use super::InteractionCtx;
use crate::{
    game::{
        Inventory, InventoryClick, ItemStack,
        components::PlayerContainer,
        events::SpawnDropMsg,
        io::{ContainerKind, OpenContainer},
        resources::{ChestViewers, OutputQueue, VoxelWorld},
    },
    protocol::packets::play_blocks::{CloseContainer, InventoryContent},
    world::BlockPos,
};
use uuid::Uuid;

/// Reconcile open Chest/Furnace screens at `pos` for all viewers except `exclude`:
/// sends refreshed slot contents + furnace properties if the block entity still exists,
/// or closes the screen and clears lid/viewer tracking if the container was removed.
pub(crate) fn sync_container_viewers(
    pos: BlockPos,
    exclude: Uuid,
    world: &VoxelWorld,
    viewers: &mut ChestViewers,
    out: &mut OutputQueue,
    mut with_viewer: impl FnMut(Uuid, &mut dyn FnMut(&mut PlayerContainer, &Inventory)),
) {
    if !viewers.0.contains_key(&pos) {
        return;
    }
    let others = viewers.others(pos, exclude);
    let chest_items = world.0.chest_items(pos);
    let furnace_data = world.0.furnace_data(pos);

    for viewer_uuid in others {
        with_viewer(viewer_uuid, &mut |container, inv| {
            let Some(open) = container.open.clone() else {
                return;
            };
            match open.kind {
                ContainerKind::Chest(cpos) if cpos == pos => {
                    if let Some(items) = &chest_items {
                        let next_state_id = open.state_id.wrapping_add(1);
                        container.open = Some(OpenContainer {
                            state_id: next_state_id,
                            ..open
                        });
                        let slots = crate::game::containers::container_slots(items, inv);
                        out.send_to(
                            viewer_uuid,
                            InventoryContent::container(
                                open.window_id,
                                next_state_id,
                                slots,
                                inv.carried(),
                            ),
                        );
                    } else {
                        container.open = None;
                        out.send_to(viewer_uuid, CloseContainer(open.window_id));
                    }
                }
                ContainerKind::Furnace(fpos) if fpos == pos => {
                    if let Some(furnace) = &furnace_data {
                        let next_state_id = open.state_id.wrapping_add(1);
                        container.open = Some(OpenContainer {
                            state_id: next_state_id,
                            ..open
                        });
                        let slots = crate::game::containers::furnace_slots(furnace, inv);
                        out.send_to(
                            viewer_uuid,
                            InventoryContent::container(
                                open.window_id,
                                next_state_id,
                                slots,
                                inv.carried(),
                            ),
                        );
                        out.send_furnace_props(
                            viewer_uuid,
                            open.window_id,
                            furnace.window_properties(),
                        );
                    } else {
                        container.open = None;
                        out.send_to(viewer_uuid, CloseContainer(open.window_id));
                    }
                }
                _ => {}
            }
        });
    }

    if chest_items.is_none() && furnace_data.is_none() {
        viewers.0.remove(&pos);
        out.chest_lid(pos, 0);
    }
}

pub(super) fn refresh_container_viewers(ctx: &mut InteractionCtx, pos: BlockPos, exclude: Uuid) {
    let InteractionCtx {
        world,
        registry,
        viewers,
        players,
        out,
        ..
    } = ctx;
    sync_container_viewers(pos, exclude, world, viewers, out, |viewer_uuid, f| {
        if let Some(&entity) = registry.players.get(&viewer_uuid)
            && let Ok(mut p) = players.get_mut(entity)
        {
            f(&mut p.container, &p.inv.0);
        }
    });
}

pub(super) fn handle_close_window(ctx: &mut InteractionCtx, uuid: Uuid, window_id: u8) {
    let Some(entity) = ctx.player_entity(uuid) else {
        return;
    };
    let (pos, closed, mut returned) = {
        let Ok(mut p) = ctx.players.get_mut(entity) else {
            return;
        };
        let closed = if let Some(open) = &p.container.open
            && (window_id == 0 || open.window_id == window_id)
        {
            p.container.open.take()
        } else {
            None
        };
        let mut returned = Vec::new();
        if window_id == 0 {
            returned.extend(p.inv.0.drain_crafting_grid());
        }
        if let Some(carried) = p.inv.0.take_carried() {
            returned.push(carried);
        }
        (p.pos.0, closed, returned)
    };

    if let Some(open) = closed {
        match open.kind {
            ContainerKind::Chest(chest_pos) => {
                let count = ctx.viewers.close(chest_pos, uuid);
                ctx.out.chest_lid(chest_pos, count);
            }
            ContainerKind::Furnace(furnace_pos) => {
                let _ = ctx.viewers.close(furnace_pos, uuid);
            }
            ContainerKind::CraftingTable { grid, .. } => {
                returned.extend(grid.into_iter().flatten());
            }
        }
    }

    if !returned.is_empty() {
        let mut overflow = Vec::new();
        if let Ok(mut p) = ctx.players.get_mut(entity) {
            for mut stack in returned {
                let added = p.inv.0.give_stack(stack);
                if added < stack.count {
                    stack.count -= added;
                    overflow.push(stack);
                }
            }
        }
        for stack in overflow {
            ctx.drops.write(SpawnDropMsg::scatter(
                [pos[0], pos[1] + 0.5, pos[2]],
                stack,
                40,
            ));
        }
        ctx.emit_inventory_if_can_interact(uuid, entity);
    }
}

pub(super) fn handle_inventory_click(
    ctx: &mut InteractionCtx,
    uuid: Uuid,
    window: u8,
    state_id: i32,
    click: InventoryClick,
) {
    let Some(entity) = ctx.player_entity(uuid) else {
        return;
    };
    let (can_interact, open) = {
        let Ok(p) = ctx.players.get(entity) else {
            return;
        };
        (p.profile.can_interact(), p.container.open.clone())
    };
    if !can_interact {
        return;
    }

    if window != 0 {
        let Some(open) = open else {
            return;
        };
        if open.window_id != window {
            return;
        }
        let next_state_id = open.state_id.wrapping_add(1);
        let world = ctx.world.0.clone();
        match open.kind {
            ContainerKind::Chest(cpos) => {
                let mut dropped: Option<ItemStack> = None;
                let (updated, slots, carried) = {
                    let Ok(mut p) = ctx.players.get_mut(entity) else {
                        return;
                    };
                    let updated = world.update_chest(cpos, |chest| {
                        let (changed, drop) =
                            crate::game::containers::apply_chest_click(chest, &mut p.inv.0, click);
                        dropped = drop;
                        changed
                    });
                    let Some(chest_items) = updated else {
                        p.container.open = None;
                        ctx.out.send_to(uuid, CloseContainer(open.window_id));
                        return;
                    };
                    p.container.open = Some(OpenContainer {
                        window_id: open.window_id,
                        kind: ContainerKind::Chest(cpos),
                        state_id: next_state_id,
                    });
                    let slots = crate::game::containers::container_slots(&chest_items, &p.inv.0);
                    (true, slots, p.inv.0.carried())
                };
                if !updated {
                    return;
                }
                if let Some(stack) = dropped {
                    ctx.throw_from_player(entity, stack);
                }
                refresh_container_viewers(ctx, cpos, uuid);
                ctx.out.send_to(
                    uuid,
                    InventoryContent::container(open.window_id, next_state_id, slots, carried),
                );
                return;
            }
            ContainerKind::CraftingTable {
                mut grid,
                mut output,
            } => {
                let (dropped, slots, carried) = {
                    let Ok(mut p) = ctx.players.get_mut(entity) else {
                        return;
                    };
                    let dropped = crate::game::containers::apply_crafting_table_click(
                        &mut grid,
                        &mut output,
                        &mut p.inv.0,
                        click,
                    );
                    p.container.open = Some(OpenContainer {
                        window_id: open.window_id,
                        kind: ContainerKind::CraftingTable { grid, output },
                        state_id: next_state_id,
                    });
                    let slots =
                        crate::game::containers::crafting_table_slots(output, &grid, &p.inv.0);
                    (dropped, slots, p.inv.0.carried())
                };
                if let Some(stack) = dropped {
                    ctx.throw_from_player(entity, stack);
                }
                ctx.out.send_to(
                    uuid,
                    InventoryContent::container(open.window_id, next_state_id, slots, carried),
                );
                return;
            }
            ContainerKind::Furnace(fpos) => {
                let mut dropped: Option<ItemStack> = None;
                let (slots, carried, props) = {
                    let Ok(mut p) = ctx.players.get_mut(entity) else {
                        return;
                    };
                    let updated = world.update_furnace(fpos, |furnace| {
                        let (changed, drop) = crate::game::containers::apply_furnace_click(
                            furnace,
                            &mut p.inv.0,
                            click,
                        );
                        dropped = drop;
                        changed
                    });
                    let Some(furnace) = updated else {
                        p.container.open = None;
                        ctx.out.send_to(uuid, CloseContainer(open.window_id));
                        return;
                    };
                    p.container.open = Some(OpenContainer {
                        window_id: open.window_id,
                        kind: ContainerKind::Furnace(fpos),
                        state_id: next_state_id,
                    });
                    let slots = crate::game::containers::furnace_slots(&furnace, &p.inv.0);
                    (slots, p.inv.0.carried(), furnace.window_properties())
                };
                if let Some(stack) = dropped {
                    ctx.throw_from_player(entity, stack);
                }
                refresh_container_viewers(ctx, fpos, uuid);
                ctx.out.send_to(
                    uuid,
                    InventoryContent::container(open.window_id, next_state_id, slots, carried),
                );
                ctx.out.send_furnace_props(uuid, open.window_id, props);
                return;
            }
        }
    }

    let mut dropped = None;
    if let Ok(mut p) = ctx.players.get_mut(entity)
        && window == 0
        && state_id == p.inv.0.state_id()
    {
        let preview = crate::game::containers::preview_player_drop(&p.inv.0, click);
        if p.inv.0.click(click) == crate::game::ClickResult::Changed {
            dropped = preview;
        }
    }
    if let Some(stack) = dropped {
        ctx.throw_from_player(entity, stack);
    }
    ctx.emit_inventory_if_can_interact(uuid, entity);
}
