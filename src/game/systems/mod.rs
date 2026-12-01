//! Modular `bevy_ecs` systems organized into ordered `GamePhase` `SystemSet`s.
pub(crate) mod combat;
pub(crate) mod drops;
pub(crate) mod interaction;
pub(crate) mod lifecycle;
pub(crate) mod movement;
pub(crate) mod world_tick;

use super::{events::GameInput, resources::InputQueue};
use bevy_ecs::{
    prelude::{Local, SystemSet, World},
    system::SystemState,
};

/// Ordered execution phases for the deterministic 20 TPS ECS schedule.
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GamePhase {
    /// Advance world clock and weather cycle.
    WorldClock,
    /// Drain `InputQueue` in strict FIFO arrival order (preserving cross-category
    /// causality across joins, leaves, view updates, controls, movement, combat, and interactions).
    GameplayInputs,
    /// Advance periodic player & world simulation (eating, hunger, environment hazards, furnaces, block physics).
    WorldSimulation,
    /// Resolve deferred `DamageMsg` events emitted by periodic simulation systems.
    DamageResolution,
    /// Spawn newly requested item drop entities from `SpawnDropMsg`.
    DropSpawn,
    /// Advance dropped item lifecycle, physics, pickup, merging, and network sync.
    DropSimulation,
    /// Flush coalesced per-tick player sync outputs (e.g. dirty inventories).
    SyncOutputs,
}

pub(crate) struct InputSystemStates {
    view: SystemState<lifecycle::ViewCtx<'static, 'static>>,
    player_control: SystemState<lifecycle::PlayerControlCtx<'static, 'static>>,
    world_control: SystemState<lifecycle::WorldControlCtx<'static, 'static>>,
    movement: SystemState<movement::MovementCtx<'static, 'static>>,
    combat: SystemState<combat::CombatCtx<'static, 'static>>,
    interaction: SystemState<interaction::InteractionCtx<'static, 'static>>,
}

impl InputSystemStates {
    fn new(world: &mut World) -> Self {
        Self {
            view: SystemState::new(world),
            player_control: SystemState::new(world),
            world_control: SystemState::new(world),
            movement: SystemState::new(world),
            combat: SystemState::new(world),
            interaction: SystemState::new(world),
        }
    }
}

/// Exclusive FIFO input-dispatch system: preserves exact cross-category causal
/// ordering within each 50ms tick (e.g. `Move(A) -> Dig(A) -> Move(B)`,
/// `Dig -> ChunksUntracked`, `Leave -> Join`, `Join -> TeleportConfirmed -> Move`).
pub(crate) fn process_inputs_system(
    world: &mut World,
    mut states: Local<Option<InputSystemStates>>,
) {
    let inputs = std::mem::take(&mut world.resource_mut::<InputQueue>().0);
    if inputs.is_empty() {
        return;
    }
    let states = states.get_or_insert_with(|| InputSystemStates::new(world));

    for input in inputs {
        match input {
            GameInput::PlayerJoin { player, inventory } => {
                lifecycle::apply_player_join(world, player, inventory);
            }
            GameInput::PlayerLeave {
                uuid,
                persist,
                snapshot,
            } => {
                lifecycle::apply_player_leave(world, uuid, persist, snapshot);
            }
            GameInput::PlayerChunkTracked { uuid, chunk } => {
                let mut ctx = states.view.get_mut(world).expect("view system state");
                lifecycle::apply_chunk_tracked(&mut ctx, uuid, chunk);
            }
            GameInput::PlayerChunksUntracked { uuid, chunks } => {
                let mut ctx = states.view.get_mut(world).expect("view system state");
                lifecycle::apply_chunks_untracked(&mut ctx, uuid, chunks);
            }
            GameInput::PlayerTeleportConfirmed { uuid } => {
                let mut ctx = states.view.get_mut(world).expect("view system state");
                lifecycle::apply_teleport_confirmed(&mut ctx, uuid);
            }
            GameInput::ControlTeleport {
                uuid,
                position,
                yaw,
                pitch,
            } => {
                let mut ctx = states
                    .player_control
                    .get_mut(world)
                    .expect("player control system state");
                lifecycle::apply_control_teleport(&mut ctx, uuid, position, yaw, pitch);
            }
            GameInput::ControlGive { uuid, item, count } => {
                let mut ctx = states
                    .player_control
                    .get_mut(world)
                    .expect("player control system state");
                lifecycle::apply_control_give(&mut ctx, uuid, item, count);
            }
            GameInput::ControlSetGameMode { uuid, mode } => {
                let mut ctx = states
                    .player_control
                    .get_mut(world)
                    .expect("player control system state");
                lifecycle::apply_control_set_game_mode(&mut ctx, uuid, mode);
            }
            GameInput::ControlAddXp { uuid, points } => {
                let mut ctx = states
                    .player_control
                    .get_mut(world)
                    .expect("player control system state");
                lifecycle::apply_control_add_xp(&mut ctx, uuid, points);
            }
            GameInput::ControlSetBlock { pos, state, reply } => {
                let mut ctx = states
                    .world_control
                    .get_mut(world)
                    .expect("world control system state");
                lifecycle::apply_control_set_block(&mut ctx, pos, state, reply);
            }
            GameInput::ControlFillBlocks {
                from,
                to,
                state,
                reply,
            } => {
                let mut ctx = states
                    .world_control
                    .get_mut(world)
                    .expect("world control system state");
                lifecycle::apply_control_fill_blocks(&mut ctx, from, to, state, reply);
            }
            GameInput::ControlSetDayTime { day_time, reply } => {
                let mut ctx = states
                    .world_control
                    .get_mut(world)
                    .expect("world control system state");
                lifecycle::apply_control_set_day_time(&mut ctx, day_time, reply);
            }
            GameInput::ControlSetWeather {
                raining,
                thundering,
                duration,
                reply,
            } => {
                let mut ctx = states
                    .world_control
                    .get_mut(world)
                    .expect("world control system state");
                lifecycle::apply_control_set_weather(&mut ctx, raining, thundering, duration, reply);
            }
            GameInput::PlayerMove {
                uuid,
                position,
                rotation,
                on_ground,
            } => {
                let mut ctx = states.movement.get_mut(world).expect("movement system state");
                movement::apply_move(&mut ctx, uuid, position, rotation, on_ground);
            }
            GameInput::PlayerEntityAction { uuid, action } => {
                let mut ctx = states.movement.get_mut(world).expect("movement system state");
                movement::apply_entity_action(&mut ctx, uuid, action);
            }
            GameInput::PlayerArmAnimation { uuid, hand } => {
                let mut ctx = states.movement.get_mut(world).expect("movement system state");
                movement::apply_arm_animation(&mut ctx, uuid, hand);
            }
            GameInput::PlayerRespawn { uuid } => {
                let mut ctx = states.movement.get_mut(world).expect("movement system state");
                movement::apply_respawn(&mut ctx, uuid);
            }
            GameInput::PlayerAttack {
                uuid,
                target_entity_id,
            } => {
                let mut ctx = states.combat.get_mut(world).expect("combat system state");
                combat::apply_attack(&mut ctx, uuid, target_entity_id);
            }
            GameInput::PlayerInteractEntity {
                uuid,
                target_entity_id,
                hand,
                location,
                sneaking,
            } => {
                let mut ctx = states.combat.get_mut(world).expect("combat system state");
                combat::apply_interact_entity(
                    &mut ctx,
                    uuid,
                    target_entity_id,
                    hand,
                    location,
                    sneaking,
                );
            }
            GameInput::PlayerDig {
                uuid,
                action,
                pos,
                face,
                sequence,
            } => {
                let mut ctx = states
                    .interaction
                    .get_mut(world)
                    .expect("interaction system state");
                interaction::apply_dig(&mut ctx, uuid, action, pos, face, sequence);
            }
            GameInput::PlayerPlace {
                uuid,
                pos,
                face,
                hand,
                hit,
                sequence,
            } => {
                if !interaction::try_use_block_or_item_on(
                    world, uuid, pos, face, hand, hit, sequence,
                ) {
                    let mut ctx = states
                        .interaction
                        .get_mut(world)
                        .expect("interaction system state");
                    interaction::apply_place_block(&mut ctx, uuid, pos, face, hand, hit, sequence);
                }
            }
            GameInput::PlayerUseItem {
                uuid,
                hand,
                sequence,
            } => {
                interaction::apply_use_item(world, uuid, hand, sequence);
            }
            GameInput::PlayerSelectSlot { uuid, slot } => {
                let mut ctx = states
                    .interaction
                    .get_mut(world)
                    .expect("interaction system state");
                interaction::apply_select_slot(&mut ctx, uuid, slot);
            }
            GameInput::PlayerCreativeSlot { uuid, slot, item } => {
                let mut ctx = states
                    .interaction
                    .get_mut(world)
                    .expect("interaction system state");
                interaction::apply_creative_slot(&mut ctx, uuid, slot, item);
            }
            GameInput::PlayerInventoryClick {
                uuid,
                window,
                state_id,
                click,
            } => {
                let mut ctx = states
                    .interaction
                    .get_mut(world)
                    .expect("interaction system state");
                interaction::apply_inventory_click(&mut ctx, uuid, window, state_id, click);
            }
            GameInput::PlayerCloseWindow { uuid, window_id } => {
                let mut ctx = states
                    .interaction
                    .get_mut(world)
                    .expect("interaction system state");
                interaction::apply_close_window(&mut ctx, uuid, window_id);
            }
        }
    }
}
