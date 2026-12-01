//! Declarative ECS systems for player entity lifecycle, view state, and
//! server/world control commands.
use crate::{
    config::GameMode,
    game::{
        Inventory, Item, Player,
        components::{
            BoundingBox, CombatState, EatingState, EntityUuid, EnvironmentState, Experience,
            Health, Hunger, MovementState, NetworkEntityId, PlayerActivity, PlayerContainer,
            PlayerInventory, PlayerMarker, PlayerProfile, PlayerSyncTracker, PlayerViewState,
            Position, Rotation, entity_pose,
        },
        events::SpawnDropMsg,
        io::{ContainerKind, GameOutput, OpenContainer},
        resources::{ChestViewers, DirtyInventories, EntityRegistry, OutputQueue, VoxelWorld},
        rules::encode_weather_packet,
    },
    protocol::packets::{
        play::{GameEvent, PlayerAbilities, SoundSource, TimeUpdate, UpdateHealth},
        play_blocks::{CloseContainer, InventoryContent, SelectedSlot},
    },
    world::{BlockPos, TimeSnapshot, WeatherEvent},
};
use bevy_ecs::{
    prelude::{Messages, Query, Res, ResMut, With, World},
    query::QueryData,
    system::SystemParam,
};
use std::{collections::HashSet, io, sync::mpsc::SyncSender};
use uuid::Uuid;

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct ControlPlayer {
    pos: &'static mut Position,
    rot: &'static mut Rotation,
    movement: &'static mut MovementState,
    profile: &'static mut PlayerProfile,
    health: &'static Health,
    hunger: &'static Hunger,
    xp: &'static mut Experience,
    inv: &'static mut PlayerInventory,
    view: &'static mut PlayerViewState,
    sync: &'static mut PlayerSyncTracker,
}

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct LeavingPlayer {
    net_id: &'static NetworkEntityId,
    uuid: &'static EntityUuid,
    profile: &'static PlayerProfile,
    pos: &'static Position,
    rot: &'static Rotation,
    movement: &'static MovementState,
    health: &'static Health,
    hunger: &'static Hunger,
    env: &'static EnvironmentState,
    xp: &'static Experience,
    activity: &'static PlayerActivity,
    inv: &'static PlayerInventory,
    container: &'static mut PlayerContainer,
}

#[derive(SystemParam)]
pub(crate) struct ViewCtx<'w, 's> {
    registry: Res<'w, EntityRegistry>,
    players: Query<
        'w,
        's,
        (&'static Position, &'static Rotation, &'static MovementState, &'static mut PlayerViewState),
        With<PlayerMarker>,
    >,
    out: ResMut<'w, OutputQueue>,
}

#[derive(SystemParam)]
pub(crate) struct PlayerControlCtx<'w, 's> {
    registry: Res<'w, EntityRegistry>,
    players: Query<'w, 's, ControlPlayer, With<PlayerMarker>>,
    dirty_inventories: ResMut<'w, DirtyInventories>,
    out: ResMut<'w, OutputQueue>,
}

#[derive(SystemParam)]
pub(crate) struct WorldControlCtx<'w, 's> {
    world: Res<'w, VoxelWorld>,
    viewers: ResMut<'w, ChestViewers>,
    registry: Res<'w, EntityRegistry>,
    players: Query<'w, 's, (&'static mut PlayerContainer, &'static PlayerInventory), With<PlayerMarker>>,
    out: ResMut<'w, OutputQueue>,
}

/// Immediately spawn an online player entity in `World` so subsequent inputs
/// in the same tick observe the spawned entity in strict FIFO order.
pub(crate) fn apply_player_join(world: &mut World, player: Box<Player>, inventory: Box<Inventory>) {
    let player = player.as_ref();
    let uuid = player.uuid;
    let entity_id = player.entity_id;
    let existing = world.resource_mut::<EntityRegistry>().players.remove(&uuid);
    if let Some(existing) = existing {
        if let Some(old_net_id) = world.get::<NetworkEntityId>(existing).map(|id| id.0) {
            world
                .resource_mut::<EntityRegistry>()
                .by_net_id
                .remove(&old_net_id);
        }
        let _ = world.despawn(existing);
    }
    let eating = player
        .eating
        .map(|(hand, item, start_tick, required_ticks)| EatingState {
            hand,
            item,
            start_tick,
            required_ticks,
        });
    let entity = world
        .spawn((
            (
                PlayerMarker,
                NetworkEntityId(entity_id),
                EntityUuid(uuid),
                PlayerProfile {
                    name: player.name.clone(),
                    game_mode: player.game_mode,
                    respawn_point: player.respawn_point,
                },
                Position(player.position),
                BoundingBox::player(),
                Rotation {
                    yaw: player.yaw,
                    pitch: player.pitch,
                },
                MovementState {
                    on_ground: player.on_ground,
                    sneaking: player.sneaking,
                    sprinting: player.sprinting,
                    fall_distance: player.fall_distance,
                },
            ),
            (
                Health {
                    current: player.health,
                    last_hurt_tick: player.last_hurt_tick,
                    last_hurt_amount: 0.0,
                    dead: player.dead,
                },
                Hunger {
                    food: player.food,
                    saturation: player.saturation,
                    exhaustion: player.exhaustion,
                    tick_timer: player.food_tick_timer,
                },
                CombatState::default(),
                EnvironmentState {
                    fire_ticks: player.fire_ticks,
                    air_supply: player.air_supply,
                },
                Experience {
                    level: player.xp_level,
                    progress: player.xp_progress,
                    total: player.xp_total,
                },
                PlayerActivity {
                    eating,
                    mining: None,
                },
                PlayerInventory(inventory.as_ref().clone()),
                PlayerContainer::default(),
                PlayerViewState {
                    tracked_chunks: HashSet::new(),
                    pending_teleport: true,
                },
                PlayerSyncTracker::from_initial(player, inventory.as_ref()),
            ),
        ))
        .id();
    let mut registry = world.resource_mut::<EntityRegistry>();
    registry.players.insert(uuid, entity);
    registry.by_net_id.insert(entity_id, entity);
}

/// Apply one transport-edge chunk tracking or teleport confirmation update.
pub(crate) fn apply_chunk_tracked(ctx: &mut ViewCtx, uuid: Uuid, chunk: [i32; 2]) {
    let Some(&entity) = ctx.registry.players.get(&uuid) else {
        return;
    };
    if let Ok((_, _, _, mut view)) = ctx.players.get_mut(entity) {
        view.tracked_chunks.insert(chunk);
    }
}

pub(crate) fn apply_chunks_untracked(ctx: &mut ViewCtx, uuid: Uuid, chunks: HashSet<[i32; 2]>) {
    let Some(&entity) = ctx.registry.players.get(&uuid) else {
        return;
    };
    if let Ok((_, _, _, mut view)) = ctx.players.get_mut(entity) {
        for chunk in chunks {
            view.tracked_chunks.remove(&chunk);
        }
    }
}

pub(crate) fn apply_teleport_confirmed(ctx: &mut ViewCtx, uuid: Uuid) {
    let Some(&entity) = ctx.registry.players.get(&uuid) else {
        return;
    };
    if let Ok((&pos, &rot, &movement, mut view)) = ctx.players.get_mut(entity) {
        view.pending_teleport = false;
        let pose = entity_pose(pos, rot, movement);
        ctx.out.push(GameOutput::PlayerPoseUpdated { uuid, pose });
    }
}

/// Apply server/admin player controls (`/tp`, `/give`, `/gamemode`).
pub(crate) fn apply_control_teleport(
    ctx: &mut PlayerControlCtx,
    uuid: Uuid,
    position: [f64; 3],
    yaw: Option<f32>,
    pitch: Option<f32>,
) {
    if !Player::position_in_bounds(position) {
        return;
    }
    let Some(&entity) = ctx.registry.players.get(&uuid) else {
        return;
    };
    let Ok(mut p) = ctx.players.get_mut(entity) else {
        return;
    };
    p.pos.0 = position;
    if let Some(y) = yaw {
        p.rot.yaw = y;
    }
    if let Some(pi) = pitch {
        p.rot.pitch = pi;
    }
    p.movement.on_ground = false;
    p.view.pending_teleport = true;
    ctx.out.push(GameOutput::PlayerTeleported {
        uuid,
        position,
        yaw: p.rot.yaw,
        pitch: p.rot.pitch,
    });
}

pub(crate) fn apply_control_give(ctx: &mut PlayerControlCtx, uuid: Uuid, item: Item, count: u32) {
    let Some(&entity) = ctx.registry.players.get(&uuid) else {
        return;
    };
    let Ok(mut p) = ctx.players.get_mut(entity) else {
        return;
    };
    p.inv.0.give(item, count);
    ctx.dirty_inventories.mark(uuid);
}

pub(crate) fn apply_control_set_game_mode(
    ctx: &mut PlayerControlCtx,
    uuid: Uuid,
    mode: GameMode,
) {
    let Some(&entity) = ctx.registry.players.get(&uuid) else {
        return;
    };
    let Ok(mut p) = ctx.players.get_mut(entity) else {
        return;
    };
    p.profile.game_mode = mode;
    ctx.dirty_inventories.clear(uuid);
    ctx.out
        .push(GameOutput::PlayerGameModeChanged { uuid, mode });
    ctx.out.send_to(uuid, GameEvent::change_game_mode(mode));
    ctx.out.send_to(uuid, PlayerAbilities(mode));
    if mode == GameMode::Survival {
        p.sync
            .record_vitals(p.health.current, p.hunger.food, p.hunger.saturation);
        ctx.out.send_to(
            uuid,
            UpdateHealth::new(p.health.current, p.hunger.food, p.hunger.saturation),
        );
    }
    if mode != GameMode::Spectator {
        ctx.out.send_to(uuid, InventoryContent::player(&p.inv.0));
        ctx.out.send_to(uuid, SelectedSlot(p.inv.0.selected()));
    }
}

pub(crate) fn apply_control_add_xp(ctx: &mut PlayerControlCtx, uuid: Uuid, points: i32) {
    let Some(&entity) = ctx.registry.players.get(&uuid) else {
        return;
    };
    let Ok(mut p) = ctx.players.get_mut(entity) else {
        return;
    };
    if p.xp.add_points(points) {
        ctx.out.play_sound(
            "minecraft:entity.player.levelup",
            SoundSource::Players,
            p.pos.0,
            0.75,
            1.0,
        );
    }
}

fn reconcile_container_at(
    pos: BlockPos,
    world: &VoxelWorld,
    viewers: &mut ChestViewers,
    registry: &EntityRegistry,
    players: &mut Query<(&mut PlayerContainer, &PlayerInventory), With<PlayerMarker>>,
    out: &mut OutputQueue,
) {
    if !viewers.0.contains_key(&pos) {
        return;
    }
    let others = viewers.others(pos, Uuid::nil());
    let chest_items = world.0.chest_items(pos);
    let furnace_data = world.0.furnace_data(pos);

    for viewer_uuid in others {
        let Some(&entity) = registry.players.get(&viewer_uuid) else {
            continue;
        };
        let Ok((mut container, inv)) = players.get_mut(entity) else {
            continue;
        };
        let Some(open) = container.open.clone() else {
            continue;
        };
        match open.kind {
            ContainerKind::Chest(cpos) if cpos == pos => {
                if let Some(items) = &chest_items {
                    let next_state_id = open.state_id.wrapping_add(1);
                    container.open = Some(OpenContainer {
                        state_id: next_state_id,
                        ..open
                    });
                    let slots = crate::game::containers::container_slots(items, &inv.0);
                    out.send_to(
                        viewer_uuid,
                        InventoryContent::container(
                            open.window_id,
                            next_state_id,
                            slots,
                            inv.0.carried(),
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
                    let slots = crate::game::containers::furnace_slots(furnace, &inv.0);
                    let props = [
                        furnace.burn_time as i16,
                        furnace.burn_total as i16,
                        furnace.cook_time as i16,
                        furnace.cook_total as i16,
                    ];
                    out.send_to(
                        viewer_uuid,
                        InventoryContent::container(
                            open.window_id,
                            next_state_id,
                            slots,
                            inv.0.carried(),
                        ),
                    );
                    out.send_furnace_props(viewer_uuid, open.window_id, props);
                } else {
                    container.open = None;
                    out.send_to(viewer_uuid, CloseContainer(open.window_id));
                }
            }
            _ => {}
        }
    }

    if chest_items.is_none() && furnace_data.is_none() {
        viewers.0.remove(&pos);
        out.chest_lid(pos, 0);
    }
}

/// Apply authoritative world commands (`/setblock`, `/fill`, `/time`, `/weather`).
pub(crate) fn apply_control_set_block(
    ctx: &mut WorldControlCtx,
    pos: BlockPos,
    state: i32,
    reply: Option<SyncSender<bool>>,
) {
    let changed = if let Some(mutation) = ctx.world.0.set_block(pos, state) {
        reconcile_container_at(
            pos,
            &ctx.world,
            &mut ctx.viewers,
            &ctx.registry,
            &mut ctx.players,
            &mut ctx.out,
        );
        ctx.out.push(GameOutput::WorldMutated {
            mutation,
            ack: None,
        });
        true
    } else {
        false
    };
    if let Some(tx) = reply {
        let _ = tx.send(changed);
    }
}

pub(crate) fn apply_control_fill_blocks(
    ctx: &mut WorldControlCtx,
    from: BlockPos,
    to: BlockPos,
    state: i32,
    reply: Option<SyncSender<io::Result<usize>>>,
) {
    let result = match ctx.world.0.fill_blocks(from, to, state) {
        Ok(mutation) => {
            let count = mutation.block_changes.len();
            if !ctx.viewers.0.is_empty() {
                for &(pos, _) in &mutation.block_changes {
                    reconcile_container_at(
                        pos,
                        &ctx.world,
                        &mut ctx.viewers,
                        &ctx.registry,
                        &mut ctx.players,
                        &mut ctx.out,
                    );
                }
            }
            ctx.out.push(GameOutput::WorldMutated {
                mutation,
                ack: None,
            });
            Ok(count)
        }
        Err(error) => Err(error),
    };
    if let Some(tx) = reply {
        let _ = tx.send(result);
    }
}

pub(crate) fn apply_control_set_day_time(
    ctx: &mut WorldControlCtx,
    day_time: i64,
    reply: Option<SyncSender<TimeSnapshot>>,
) {
    let snap = ctx.world.0.set_day_time(day_time);
    ctx.out.broadcast_global(TimeUpdate {
        world_age: snap.world_age,
        time_of_day: snap.day_time,
    });
    if let Some(tx) = reply {
        let _ = tx.send(snap);
    }
}

pub(crate) fn apply_control_set_weather(
    ctx: &mut WorldControlCtx,
    raining: bool,
    thundering: bool,
    duration: u32,
    reply: Option<SyncSender<Vec<WeatherEvent>>>,
) {
    let events = ctx.world.0.set_weather(raining, thundering, duration);
    for &event in &events {
        ctx.out.broadcast_global(encode_weather_packet(event));
    }
    if let Some(tx) = reply {
        let _ = tx.send(events);
    }
}

/// Immediately despawn a departing player, return crafting/cursor items,
/// close chest viewers, and emit `PersistPlayer` / snapshot replies.
pub(crate) fn apply_player_leave(
    world: &mut World,
    uuid: Uuid,
    persist: bool,
    snapshot: Option<SyncSender<(Box<Player>, Box<Inventory>)>>,
) {
    let Some(entity) = world.resource_mut::<EntityRegistry>().players.remove(&uuid) else {
        return;
    };
    world.resource_mut::<DirtyInventories>().clear(uuid);
    let extracted = {
        let mut query = world.query_filtered::<LeavingPlayer, With<PlayerMarker>>();
        query.get_mut(world, entity).ok().map(|mut p| {
            let player = Player {
                entity_id: p.net_id.0,
                uuid: p.uuid.0,
                name: p.profile.name.clone(),
                game_mode: p.profile.game_mode,
                position: p.pos.0,
                yaw: p.rot.yaw,
                pitch: p.rot.pitch,
                on_ground: p.movement.on_ground,
                sneaking: p.movement.sneaking,
                sprinting: p.movement.sprinting,
                health: p.health.current,
                food: p.hunger.food,
                saturation: p.hunger.saturation,
                exhaustion: p.hunger.exhaustion,
                food_tick_timer: p.hunger.tick_timer,
                eating: p
                    .activity
                    .eating
                    .map(|e| (e.hand, e.item, e.start_tick, e.required_ticks)),
                fall_distance: p.movement.fall_distance,
                dead: p.health.dead,
                last_hurt_tick: p.health.last_hurt_tick,
                respawn_point: p.profile.respawn_point,
                fire_ticks: p.env.fire_ticks,
                air_supply: p.env.air_supply,
                xp_level: p.xp.level,
                xp_progress: p.xp.progress,
                xp_total: p.xp.total,
            };
            let inventory = p.inv.0.clone();
            let open_container = p.container.open.take();
            (player, inventory, open_container)
        })
    };
    if let Some((ref player, _, _)) = extracted {
        world
            .resource_mut::<EntityRegistry>()
            .by_net_id
            .remove(&player.entity_id);
    }
    let _ = world.despawn(entity);
    let Some((player, mut inventory, open_container)) = extracted else {
        return;
    };

    let ppos = player.position;
    let mut returned = Vec::new();
    if let Some(carried) = inventory.take_carried() {
        returned.push(carried);
    }
    returned.extend(inventory.drain_crafting_grid());
    if let Some(open) = open_container
        && let ContainerKind::CraftingTable { grid, .. } = open.kind
    {
        returned.extend(grid.into_iter().flatten());
    }
    let mut overflow = Vec::new();
    for mut stack in returned {
        let added = inventory.give_stack(stack);
        if added < stack.count {
            stack.count -= added;
            overflow.push(stack);
        }
    }
    if !overflow.is_empty() {
        let mut drops = world.resource_mut::<Messages<SpawnDropMsg>>();
        for stack in overflow {
            drops.write(SpawnDropMsg::scatter(ppos, stack, 40));
        }
    }

    let voxel = world.resource::<VoxelWorld>().0.clone();
    let closed_containers = world.resource_mut::<ChestViewers>().remove_player(uuid);
    let mut out = world.resource_mut::<OutputQueue>();
    for (container_pos, count) in closed_containers {
        if voxel.chest_items(container_pos).is_some() {
            out.chest_lid(container_pos, count);
        }
    }

    if let Some(tx) = snapshot {
        let _ = tx.send((Box::new(player.clone()), Box::new(inventory.clone())));
    }

    if persist {
        tracing::info!(
            player = %player.name,
            uuid = %uuid,
            "left the game"
        );
        out.push(GameOutput::PersistPlayer {
            player: Box::new(player),
            inventory: Box::new(inventory),
        });
    }
}
