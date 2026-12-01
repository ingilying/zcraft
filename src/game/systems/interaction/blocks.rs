//! Block digging, placement, and unified `GameEffects` application.
use super::{InteractionCtx, containers::refresh_container_viewers};
use crate::{
    game::{
        Hand, ItemStack,
        components::{
            MiningState, add_exhaustion, player_eye_position, player_in_reach,
            player_intersects_block, position_in_reach,
        },
        events::SpawnDropMsg,
        io::{ContainerKind, ContainerOpenSync, GameOutput, OpenContainer},
    },
    world::BlockPos,
};
use bevy_ecs::prelude::Entity;
use uuid::Uuid;

#[derive(Clone, Copy)]
enum BlockAction {
    Dig {
        pos: BlockPos,
        face: u8,
        kind: i32,
    },
    Place {
        support: BlockPos,
        face: i32,
        hand: i32,
        hit: [f32; 3],
    },
}

fn interact_block(
    ctx: &mut InteractionCtx,
    uuid: Uuid,
    action: BlockAction,
    sequence: i32,
    tick: u64,
) {
    let Some(entity) = ctx.player_entity(uuid) else {
        return;
    };
    let (
        entity_id,
        can_interact,
        is_survival,
        reach,
        player_pos,
        player_rot,
        player_move,
        dead,
        mining_state,
        pending_teleport,
        main_hand_stack,
        place_hand_stack,
    ) = {
        let Ok(p) = ctx.players.get(entity) else {
            return;
        };
        let place_stack = match action {
            BlockAction::Place { hand, .. } => Hand::from_wire(hand).and_then(|h| p.inv.0.hand(h)),
            BlockAction::Dig { .. } => None,
        };
        (
            p.net_id.0,
            p.profile.can_interact(),
            p.profile.is_survival(),
            p.profile.block_reach(),
            *p.pos,
            *p.rot,
            *p.movement,
            p.health.dead,
            p.activity.mining,
            p.view.pending_teleport,
            p.inv.0.hand(Hand::Main),
            place_stack,
        )
    };

    if !can_interact || dead {
        ctx.out.push(GameOutput::BlockAckOnly {
            player: uuid,
            sequence,
        });
        return;
    }

    let world = ctx.world.0.clone();

    // Survival mining start/cancel without triggering block correction.
    if is_survival && let BlockAction::Dig { pos, face, kind } = action {
        if kind == 1 {
            if let Some(mining) = mining_state {
                if let Ok(mut p) = ctx.players.get_mut(entity) {
                    p.activity.mining = None;
                }
                ctx.out.push(GameOutput::BlockDestruction {
                    entity_id,
                    pos: mining.target,
                    stage: 0xff,
                });
            }
            ctx.out.push(GameOutput::BlockAckOnly {
                player: uuid,
                sequence,
            });
            return;
        }
        if kind == 0 {
            let chunk_tracked = ctx
                .players
                .get(entity)
                .is_ok_and(|p| p.view.tracked_chunks.contains(&pos.chunk()));
            let valid = pos.valid() && chunk_tracked;
            let reachable = valid && position_in_reach(player_pos, reach, pos);
            let current = world.block_at(pos);
            if face < 6
                && reachable
                && current != crate::game::AIR_STATE
                && let Some(def) = crate::game::block_by_state(current)
                && def.hardness > 0.0
            {
                if let Ok(mut p) = ctx.players.get_mut(entity) {
                    p.activity.mining = Some(MiningState {
                        target: pos,
                        start_tick: tick,
                    });
                }
                ctx.out.push(GameOutput::BlockDestruction {
                    entity_id,
                    pos,
                    stage: 0,
                });
                ctx.out.push(GameOutput::BlockAckOnly {
                    player: uuid,
                    sequence,
                });
                return;
            }
        }
    }

    let mut survival_dig_drops: Vec<(BlockPos, ItemStack)> = Vec::new();
    let mut survival_tool_damage: u32 = 0;
    let mut survival_consume_hand: Option<Hand> = None;
    let mut dig_exhaustion = false;
    let mut extra_edits: Vec<(BlockPos, i32)> = Vec::new();
    let mut broken_chest_pos: Option<BlockPos> = None;
    let mut broken_chest_items: Vec<ItemStack> = Vec::new();
    let mut broken_block_event: Option<(BlockPos, i32)> = None;
    let mut clear_break_anim: Option<(i32, BlockPos)> = None;
    let mut clear_mining_comp = false;

    let (positions, edit) = {
        let Ok(p_view) = ctx.players.get(entity) else {
            return;
        };
        let tracked = &p_view.view.tracked_chunks;
        let valid = |pos: BlockPos| pos.valid() && tracked.contains(&pos.chunk());
        let reachable = |pos: BlockPos| valid(pos) && position_in_reach(player_pos, reach, pos);
        // Tracked chunks are already loaded in memory; for out-of-view neighbors,
        // use non-loading lookup so interactions never force disk I/O or chunk gen.
        let read_neighbor_block = |pos: BlockPos| -> Option<i32> {
            if !pos.valid() {
                return None;
            }
            if tracked.contains(&pos.chunk()) {
                Some(world.block_at(pos))
            } else {
                world.block_at_if_loaded(pos)
            }
        };

        match action {
            BlockAction::Dig { pos, face, kind } => {
                let current = world.block_at(pos);
                let edit = if !is_survival {
                    if kind == 0 && face < 6 && reachable(pos) && current != crate::game::AIR_STATE
                    {
                        Some((pos, crate::game::AIR_STATE))
                    } else {
                        None
                    }
                } else if face < 6 && reachable(pos) && current != crate::game::AIR_STATE {
                    crate::game::registry().state_by_id(current).and_then(
                        |(block_idx, _block_def, state_def)| {
                            if state_def.hardness < 0.0 {
                                return None;
                            }
                            let tool_stack = main_hand_stack;
                            let tool_item = tool_stack.map(|s| s.item);
                            let can_harvest = !state_def.correct_tool
                                || crate::game::registry().correct_for_drops(tool_item, block_idx);
                            let allowed = if state_def.hardness == 0.0 {
                                kind == 0 || kind == 2
                            } else if kind == 2 {
                                let mut speed = if can_harvest {
                                    crate::game::registry()
                                        .tool_speed(tool_item, block_idx)
                                        .max(1.0)
                                } else {
                                    1.0
                                };
                                if !player_move.on_ground {
                                    speed /= 5.0;
                                }
                                let eye = player_eye_position(player_pos);
                                let eye_pos = BlockPos([
                                    eye[0].floor() as i32,
                                    eye[1].floor() as i32,
                                    eye[2].floor() as i32,
                                ]);
                                if read_neighbor_block(eye_pos)
                                    .and_then(|s| crate::game::registry().state_by_id(s))
                                    .is_some_and(|(_, def, _)| def.name == "minecraft:water")
                                {
                                    speed /= 5.0;
                                }
                                let expected = f64::from(state_def.hardness)
                                    * if can_harvest { 1.5 } else { 5.0 }
                                    / f64::from(speed);
                                mining_state.is_some_and(|mining| {
                                    clear_mining_comp = true;
                                    clear_break_anim = Some((entity_id, mining.target));
                                    mining.target == pos
                                        && (tick.saturating_sub(mining.start_tick) as f64) * 0.05
                                            >= expected * 0.7
                                })
                            } else {
                                false
                            };
                            if !allowed {
                                return None;
                            }
                            if state_def.hardness > 0.0 {
                                let is_sword = tool_stack
                                    .is_some_and(|s| s.definition().name.ends_with("_sword"));
                                survival_tool_damage = if is_sword { 2 } else { 1 };
                            }
                            if can_harvest {
                                for stack in crate::game::block_drops(current, tool_item) {
                                    survival_dig_drops.push((pos, stack));
                                }
                            }
                            Some((pos, crate::game::AIR_STATE))
                        },
                    )
                } else {
                    None
                };
                if edit.is_some() {
                    broken_block_event = Some((pos, current));
                    dig_exhaustion = is_survival;
                    let drops = crate::game::block_behavior(current).container_drops(&world, pos);
                    if !drops.is_empty()
                        || world.chest_items(pos).is_some()
                        || world.furnace_data(pos).is_some()
                    {
                        broken_chest_pos = Some(pos);
                        broken_chest_items.extend(drops);
                    }
                    if let Some(other) = crate::game::paired_block_pos(pos, current)
                        && read_neighbor_block(other).is_some_and(|s| s != crate::game::AIR_STATE)
                    {
                        extra_edits.push((other, crate::game::AIR_STATE));
                    }
                    for [dx, dy, dz] in [
                        [0, 1, 0],
                        [0, -1, 0],
                        [1, 0, 0],
                        [-1, 0, 0],
                        [0, 0, 1],
                        [0, 0, -1],
                    ] {
                        let npos = BlockPos([pos.0[0] + dx, pos.0[1] + dy, pos.0[2] + dz]);
                        let Some(nstate) = read_neighbor_block(npos) else {
                            continue;
                        };
                        if let Some([sx, sy, sz]) = crate::game::required_support_offset(nstate)
                            && BlockPos([npos.0[0] + sx, npos.0[1] + sy, npos.0[2] + sz]) == pos
                        {
                            extra_edits.push((npos, crate::game::AIR_STATE));
                            if is_survival {
                                for stack in crate::game::block_drops(nstate, None) {
                                    survival_dig_drops.push((npos, stack));
                                }
                            }
                        }
                    }
                }
                ([Some(pos), None], edit)
            }
            BlockAction::Place {
                support,
                face,
                hand,
                hit,
            } => {
                let place = support.on_face(face);
                let edit = place.and_then(|pos| {
                    let hand = Hand::from_wire(hand)?;
                    let stack = place_hand_stack?;
                    let block = stack.definition().block?;
                    let support_state = world.block_at(support);
                    let target_state = world.block_at(pos);
                    let support_block = crate::game::block_by_state(support_state)?;
                    let target_block = crate::game::block_by_state(target_state)?;
                    if !hit.iter().all(|f| (0.0..=1.0).contains(f))
                        || !reachable(support)
                        || support_block.replaceable
                    {
                        return None;
                    }
                    let placement = crate::game::resolve_placement(
                        block,
                        crate::game::PlacementContext {
                            yaw: player_rot.yaw,
                            pitch: player_rot.pitch,
                            face,
                            hit,
                            support_state,
                            target_state,
                        },
                    )?;
                    let resolved = match placement {
                        crate::game::PlacementResult::MergeSupport(material) => {
                            let placed = crate::game::block_by_state(material)?;
                            (!placed.collision || !player_intersects_block(player_pos, support))
                                .then_some((support, material))
                        }
                        crate::game::PlacementResult::PlaceTarget(mut material) => {
                            let placed = crate::game::block_by_state(material)?;
                            if let Some([sx, sy, sz]) =
                                crate::game::required_support_offset(material)
                            {
                                let sup_pos = BlockPos([pos.0[0] + sx, pos.0[1] + sy, pos.0[2] + sz]);
                                if !read_neighbor_block(sup_pos)
                                    .is_some_and(crate::game::is_solid_support)
                                {
                                    return None;
                                }
                            }
                            material = crate::game::resolve_stairs_shape(pos, material, |p| {
                                read_neighbor_block(p).unwrap_or(crate::game::AIR_STATE)
                            });
                            let target_ok = target_block.replaceable
                                || crate::game::registry()
                                    .state_by_id(target_state)
                                    .is_some_and(|(tb, _, _)| tb == block);
                            (reachable(pos)
                                && target_ok
                                && (!placed.collision || !player_intersects_block(player_pos, pos)))
                            .then_some((pos, material))
                        }
                        crate::game::PlacementResult::PlacePair {
                            primary,
                            secondary_offset: [dx, dy, dz],
                            secondary,
                        } => {
                            let pos2 = BlockPos([pos.0[0] + dx, pos.0[1] + dy, pos.0[2] + dz]);
                            let p1 = crate::game::block_by_state(primary)?;
                            let p2 = crate::game::block_by_state(secondary)?;
                            let t2 = crate::game::block_by_state(read_neighbor_block(pos2)?)?;
                            let ok = reachable(pos)
                                && valid(pos2)
                                && target_block.replaceable
                                && t2.replaceable
                                && (!p1.collision || !player_intersects_block(player_pos, pos))
                                && (!p2.collision || !player_intersects_block(player_pos, pos2));
                            if ok {
                                extra_edits.push((pos2, secondary));
                                Some((pos, primary))
                            } else {
                                None
                            }
                        }
                    };
                    if resolved.is_some() && is_survival {
                        survival_consume_hand = Some(hand);
                    }
                    resolved
                });
                ([Some(support), place], edit)
            }
        }
    };

    if (clear_mining_comp || dig_exhaustion)
        && let Ok(mut p) = ctx.players.get_mut(entity)
    {
        if clear_mining_comp {
            p.activity.mining = None;
        }
        if dig_exhaustion {
            add_exhaustion(&mut p.hunger, true, false, 0.005);
        }
    }
    if let Some((eid, mpos)) = clear_break_anim {
        ctx.out.push(GameOutput::BlockDestruction {
            entity_id: eid,
            pos: mpos,
            stage: 0xff,
        });
    }

    if !pending_teleport
        && let Some((pos, material)) = edit
        && let Some(mutation) = world.set_block(pos, material)
    {
        ctx.out.push(GameOutput::WorldMutatedWithAck {
            actor: uuid,
            chunk: pos.chunk(),
            mutation,
            sequence,
        });
        if let Some((bpos, old_state)) = broken_block_event {
            ctx.out.push(GameOutput::LevelEvent {
                pos: bpos,
                event_id: 2001, // vanilla LevelEvent.PARTICLES_DESTROY_BLOCK (break sound + particles)
                data: old_state,
            });
        }

        for (epos, estate) in extra_edits {
            if let Some(m) = world.set_block(epos, estate) {
                ctx.out.push(GameOutput::WorldMutated(m));
            }
        }
        let neighbor_stairs: Vec<(BlockPos, i32)> = {
            let Ok(p_view) = ctx.players.get(entity) else {
                return;
            };
            let tracked = &p_view.view.tracked_chunks;
            let read_nb = |npos: BlockPos| -> Option<i32> {
                if !npos.valid() {
                    return None;
                }
                if tracked.contains(&npos.chunk()) {
                    Some(world.block_at(npos))
                } else {
                    world.block_at_if_loaded(npos)
                }
            };
            [[1, 0], [-1, 0], [0, 1], [0, -1]]
                .into_iter()
                .filter_map(|[dx, dz]| {
                    let npos = BlockPos([pos.0[0] + dx, pos.0[1], pos.0[2] + dz]);
                    let nstate = read_nb(npos)?;
                    let updated = crate::game::resolve_stairs_shape(npos, nstate, |p| {
                        read_nb(p).unwrap_or(crate::game::AIR_STATE)
                    });
                    (updated != nstate).then_some((npos, updated))
                })
                .collect()
        };
        for (npos, updated) in neighbor_stairs {
            if let Some(m) = world.set_block(npos, updated) {
                ctx.out.push(GameOutput::WorldMutated(m));
            }
        }

        if let Some(cpos) = broken_chest_pos {
            let drop_xyz = [
                f64::from(cpos.0[0]) + 0.5,
                f64::from(cpos.0[1]) + 0.5,
                f64::from(cpos.0[2]) + 0.5,
            ];
            for stack in broken_chest_items {
                ctx.drops.write(SpawnDropMsg::scatter(drop_xyz, stack, 10));
            }
            refresh_container_viewers(ctx, cpos, Uuid::nil());
        }

        let mut inv_changed = false;
        if let Ok(mut p) = ctx.players.get_mut(entity) {
            if survival_tool_damage > 0 {
                inv_changed |= p.inv.0.damage_hand(Hand::Main, survival_tool_damage)
                    == crate::game::ClickResult::Changed;
            }
            if let Some(hand) = survival_consume_hand {
                inv_changed |= p.inv.0.drop_hand(hand, false) == crate::game::ClickResult::Changed;
            }
        }
        for (drop_pos, stack) in survival_dig_drops {
            let drop_xyz = [
                f64::from(drop_pos.0[0]) + 0.5,
                f64::from(drop_pos.0[1]) + 0.5,
                f64::from(drop_pos.0[2]) + 0.5,
            ];
            ctx.drops.write(SpawnDropMsg::scatter(drop_xyz, stack, 10));
        }
        if inv_changed {
            ctx.emit_equipment(uuid, entity);
            ctx.emit_inventory_if_can_interact(uuid, entity);
        }
        return;
    }

    let corrections: Vec<(BlockPos, i32)> = {
        let tracked = ctx.players.get(entity).ok();
        positions
            .into_iter()
            .flatten()
            .filter(|&pos| {
                pos.valid()
                    && tracked.as_ref().is_some_and(|p| p.view.tracked_chunks.contains(&pos.chunk()))
            })
            .map(|pos| (pos, world.block_at(pos)))
            .collect()
    };
    ctx.out.push(GameOutput::BlockCorrected {
        player: uuid,
        corrections,
        sequence,
    });
}

pub(super) fn handle_dig(
    ctx: &mut InteractionCtx,
    uuid: Uuid,
    action: i32,
    pos: BlockPos,
    face: u8,
    sequence: i32,
    tick: u64,
) {
    let Some(entity) = ctx.player_entity(uuid) else {
        return;
    };
    match action {
        0..=2 => interact_block(
            ctx,
            uuid,
            BlockAction::Dig {
                pos,
                face,
                kind: action,
            },
            sequence,
            tick,
        ),
        3 | 4 => {
            let all = action == 3;
            let dropped = {
                let Ok(mut p) = ctx.players.get_mut(entity) else {
                    return;
                };
                let preview = p.inv.0.hand(Hand::Main).map(|mut s| {
                    if !all {
                        s.count = 1;
                    }
                    s
                });
                if p.inv.0.drop_hand(Hand::Main, all) == crate::game::ClickResult::Changed {
                    preview
                } else {
                    None
                }
            };
            if let Some(stack) = dropped {
                ctx.throw_from_player(entity, stack);
            }
            ctx.emit_equipment(uuid, entity);
            ctx.emit_inventory_if_can_interact(uuid, entity);
        }
        5 => {
            if let Ok(mut p) = ctx.players.get_mut(entity) {
                p.activity.eating = None;
            }
        }
        6 => {
            if let Ok(mut p) = ctx.players.get_mut(entity) {
                p.inv.0.swap_hands();
            }
            ctx.emit_equipment(uuid, entity);
            ctx.emit_inventory_if_can_interact(uuid, entity);
        }
        _ => ctx.emit_inventory_if_can_interact(uuid, entity),
    }
}

pub(super) fn handle_place(
    ctx: &mut InteractionCtx,
    uuid: Uuid,
    pos: BlockPos,
    face: i32,
    hand: i32,
    hit: [f32; 3],
    sequence: i32,
) {
    let Some(entity) = ctx.player_entity(uuid) else {
        return;
    };
    let can_use_block = ctx.players.get(entity).is_ok_and(|p| {
        p.profile.can_interact()
            && !p.health.dead
            && !p.movement.sneaking
            && pos.valid()
            && p.view.tracked_chunks.contains(&pos.chunk())
            && player_in_reach(*p.pos, p.profile, pos)
            && !p.view.pending_teleport
    });

    let tick = ctx.clock.tick;
    let effects = if can_use_block {
        let clicked_state = ctx.world.0.block_at(pos);
        ctx.with_use_context(entity, |use_ctx| {
            crate::game::block_behavior(clicked_state).on_use(use_ctx, pos, clicked_state)
        })
        .unwrap_or_else(crate::game::GameEffects::pass)
    } else {
        crate::game::GameEffects::pass()
    };

    if effects.handled {
        apply_game_effects(ctx, uuid, entity, effects, sequence);
        return;
    }

    interact_block(
        ctx,
        uuid,
        BlockAction::Place {
            support: pos,
            face,
            hand,
            hit,
        },
        sequence,
        tick,
    );
}

pub(super) fn apply_game_effects(
    ctx: &mut InteractionCtx,
    uuid: Uuid,
    entity: Entity,
    effects: crate::game::GameEffects,
    sequence: i32,
) {
    let world = ctx.world.0.clone();
    for (upos, ustate) in effects.block_updates {
        if let Some(m) = world.set_block(upos, ustate) {
            ctx.out.push(GameOutput::WorldMutated(m));
        }
    }
    if let Some(day_time) = effects.set_day_time {
        let time = world.set_day_time(day_time);
        ctx.out.push(GameOutput::TimeUpdated(time));
    }
    if let Some(duration) = effects.clear_weather_ticks {
        for event in world.set_weather(false, false, duration) {
            ctx.out.push(GameOutput::WeatherChanged(event));
        }
    }
    for msg in effects.broadcast_messages {
        ctx.out.push(GameOutput::BroadcastSystemChat(msg));
    }
    if !effects.player_drops.is_empty()
        && let Ok(p) = ctx.players.get(entity)
    {
        for stack in effects.player_drops {
            ctx.drops.write(SpawnDropMsg::scatter(
                [p.pos.0[0], p.pos.0[1] + 0.5, p.pos.0[2]],
                stack,
                10,
            ));
        }
    }
    for message in effects.player_messages {
        ctx.out
            .push(GameOutput::PlayerSystemMessage { uuid, message });
    }
    for sound in effects.sounds {
        ctx.out.push(GameOutput::PlaySound {
            position: sound.position,
            sound_id: sound.sound_id,
            source: sound.source,
            volume: sound.volume,
            pitch: sound.pitch,
        });
    }

    if let Some(screen) = effects.open_screen {
        let inv = ctx
            .players
            .get(entity)
            .map(|p| p.inv.0.clone())
            .expect("player inventory");
        match screen {
            crate::game::ContainerScreen::CraftingTable => {
                let window_id = ctx.allocate_window_id(entity);
                if let Ok(mut p) = ctx.players.get_mut(entity) {
                    p.container.open = Some(OpenContainer {
                        window_id,
                        kind: ContainerKind::CraftingTable {
                            grid: [None; 9],
                            output: None,
                        },
                        state_id: 0,
                    });
                }
                let slots = crate::game::containers::crafting_table_slots(None, &[None; 9], &inv);
                ctx.out.push(GameOutput::ContainerOpened {
                    uuid,
                    window_id,
                    screen: ContainerOpenSync::CraftingTable {
                        slots,
                        carried: inv.carried(),
                    },
                });
            }
            crate::game::ContainerScreen::Furnace(fpos) => {
                if let Some(furnace) = world.furnace_data(fpos) {
                    let window_id = ctx.allocate_window_id(entity);
                    if let Ok(mut p) = ctx.players.get_mut(entity) {
                        p.container.open = Some(OpenContainer {
                            window_id,
                            kind: ContainerKind::Furnace(fpos),
                            state_id: 0,
                        });
                    }
                    let _ = ctx.viewers.open(fpos, uuid);
                    let slots = crate::game::containers::furnace_slots(&furnace, &inv);
                    let properties = [
                        furnace.burn_time as i16,
                        furnace.burn_total as i16,
                        furnace.cook_time as i16,
                        furnace.cook_total as i16,
                    ];
                    ctx.out.push(GameOutput::ContainerOpened {
                        uuid,
                        window_id,
                        screen: ContainerOpenSync::Furnace {
                            slots,
                            carried: inv.carried(),
                            properties,
                        },
                    });
                }
            }
            crate::game::ContainerScreen::Chest(cpos) => {
                if let Some(chest_items) = world.chest_items(cpos) {
                    let window_id = ctx.allocate_window_id(entity);
                    if let Ok(mut p) = ctx.players.get_mut(entity) {
                        p.container.open = Some(OpenContainer {
                            window_id,
                            kind: ContainerKind::Chest(cpos),
                            state_id: 0,
                        });
                    }
                    let viewer_count = ctx.viewers.open(cpos, uuid);
                    let slots = crate::game::containers::container_slots(&chest_items, &inv);
                    ctx.out.push(GameOutput::ChestLidUpdated {
                        pos: cpos,
                        viewer_count,
                    });
                    ctx.out.push(GameOutput::ContainerOpened {
                        uuid,
                        window_id,
                        screen: ContainerOpenSync::Chest {
                            slots,
                            carried: inv.carried(),
                        },
                    });
                }
            }
        }
    }

    if effects.inventory_changed {
        ctx.emit_equipment(uuid, entity);
        ctx.dirty_inventories.mark(uuid);
    }

    ctx.out.push(GameOutput::BlockAckOnly {
        player: uuid,
        sequence,
    });
}
