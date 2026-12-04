//! `GameEngine`: self-contained `bevy_ecs` World + ordered `GamePhase` Schedule
//! with zero network IO.
use super::{
    components::{
        EntityUuid, ItemDropMarker, ItemStackComp, MovementState, NetworkEntityId, PlayerInventory,
        PlayerProfile, Position, Rotation, Velocity, entity_pose,
    },
    events::{init_messages, update_messages},
    io::{DropSnapshot, GameInput, GameOutput, PlayerSnapshot},
    resources::{
        ChestViewers, DirtyInventories, EntityIdAllocator, EntityRegistry, InputQueue,
        LoadedEntityChunks, OutputQueue, TickClock, VoxelWorld,
    },
    systems::{
        GamePhase,
        combat::process_damage_system,
        drops::spawn_item_drops_system,
        mobs::{
            active_chunk_mob_snapshots, snapshot_mobs, sync_mobs_system, tick_mob_spawning_system,
            tick_mobs_system,
        },
        process_inputs_system,
        world_tick::{
            drop_age_and_despawn_system, drop_merge_system, drop_network_sync_system,
            drop_pickup_system, entity_physics_system, sync_player_state_system,
            tick_block_physics_system, tick_environment_system, tick_furnaces_system,
            tick_player_eating_system, tick_player_food_system, tick_world_clock_system,
        },
    },
};
use crate::{game::Inventory, world::World as VoxelTerrain};
use bevy_ecs::prelude::{IntoScheduleConfigs, Schedule, With, World};
use std::sync::Arc;
use uuid::Uuid;

fn add_input_phases(schedule: &mut Schedule) {
    schedule.add_systems(process_inputs_system.in_set(GamePhase::GameplayInputs));
    schedule.add_systems(process_damage_system.in_set(GamePhase::DamageResolution));
    schedule.add_systems(spawn_item_drops_system.in_set(GamePhase::DropSpawn));
}

/// Authoritative game simulation engine powered by `bevy_ecs`.
///
/// Owns all player entities, item drop entities, container viewers, and runs a
/// deterministic fixed-timestep 20 TPS ECS schedule organized into ordered
/// `GamePhase` `SystemSet`s. Has zero dependency on sockets, sessions, or
/// protocol framing.
pub struct GameEngine {
    ecs: World,
    tick_schedule: Schedule,
    drain_schedule: Schedule,
}

impl GameEngine {
    pub fn new(world: Arc<VoxelTerrain>, entity_ids: Arc<EntityIdAllocator>) -> Self {
        let mut ecs = World::new();
        ecs.insert_resource(VoxelWorld(world));
        ecs.insert_resource(EntityRegistry::new(entity_ids));
        ecs.insert_resource(ChestViewers::default());
        ecs.insert_resource(LoadedEntityChunks::default());
        ecs.insert_resource(TickClock::default());
        ecs.insert_resource(InputQueue::default());
        ecs.insert_resource(OutputQueue::default());
        ecs.insert_resource(DirtyInventories::default());
        init_messages(&mut ecs);

        let mut tick_schedule = Schedule::default();
        tick_schedule.configure_sets(
            (
                GamePhase::WorldClock,
                GamePhase::GameplayInputs,
                GamePhase::WorldSimulation,
                GamePhase::DamageResolution,
                GamePhase::DropSpawn,
                GamePhase::DropSimulation,
                GamePhase::SyncOutputs,
            )
                .chain(),
        );
        tick_schedule.add_systems(tick_world_clock_system.in_set(GamePhase::WorldClock));
        add_input_phases(&mut tick_schedule);
        tick_schedule.add_systems(
            (
                tick_player_eating_system,
                tick_player_food_system,
                tick_environment_system,
                tick_mobs_system,
                tick_mob_spawning_system,
                tick_furnaces_system,
                tick_block_physics_system,
            )
                .chain()
                .in_set(GamePhase::WorldSimulation),
        );
        tick_schedule.add_systems(
            (
                drop_age_and_despawn_system,
                entity_physics_system,
                drop_pickup_system,
                drop_merge_system,
                drop_network_sync_system,
            )
                .chain()
                .in_set(GamePhase::DropSimulation),
        );
        tick_schedule.add_systems(
            (sync_player_state_system, sync_mobs_system).in_set(GamePhase::SyncOutputs),
        );

        let mut drain_schedule = Schedule::default();
        drain_schedule.configure_sets(
            (
                GamePhase::GameplayInputs,
                GamePhase::DamageResolution,
                GamePhase::DropSpawn,
                GamePhase::SyncOutputs,
            )
                .chain(),
        );
        add_input_phases(&mut drain_schedule);
        drain_schedule.add_systems(
            (sync_player_state_system, sync_mobs_system).in_set(GamePhase::SyncOutputs),
        );

        Self {
            ecs,
            tick_schedule,
            drain_schedule,
        }
    }

    /// Queue an inbound action for the next authoritative `tick()` call.
    pub fn push_input(&mut self, input: GameInput) {
        self.ecs.resource_mut::<InputQueue>().0.push(input);
    }

    /// Drain queued inputs without advancing world simulation ticks.
    /// Used only for headless (no game-loop thread) calls and graceful shutdown drain.
    pub(crate) fn drain_inputs_only(&mut self) -> Vec<GameOutput> {
        if !self.ecs.resource::<InputQueue>().0.is_empty() {
            self.drain_schedule.run(&mut self.ecs);
            update_messages(&mut self.ecs);
        }
        self.ecs.resource_mut::<OutputQueue>().drain()
    }

    /// Advance the entire game simulation by one authoritative 20 TPS tick:
    /// increments `TickClock`, runs the ordered `GamePhase` ECS schedule, and
    /// drains emitted outbound sync events.
    pub fn tick(&mut self) -> Vec<GameOutput> {
        {
            let mut clock = self.ecs.resource_mut::<TickClock>();
            clock.tick = clock.tick.wrapping_add(1);
        }
        self.tick_schedule.run(&mut self.ecs);
        update_messages(&mut self.ecs);
        self.ecs.resource_mut::<OutputQueue>().drain()
    }

    /// Current authoritative tick count.
    pub fn tick_count(&self) -> u64 {
        self.ecs.resource::<TickClock>().tick
    }

    /// Snapshot all active item drop entities (for joining/respawning players).
    pub fn existing_drops(&mut self) -> Vec<DropSnapshot> {
        let mut query = self.ecs.query_filtered::<(
            &NetworkEntityId,
            &EntityUuid,
            &Position,
            &Velocity,
            &ItemStackComp,
        ), With<ItemDropMarker>>();
        query
            .iter(&self.ecs)
            .map(|(id, uuid, pos, vel, stack)| DropSnapshot {
                id: id.0,
                uuid: uuid.0,
                position: pos.0,
                velocity: vel.0,
                stack: stack.0,
            })
            .collect()
    }

    /// Read-only snapshot of an online player entity.
    pub fn player_snapshot(&self, uuid: Uuid) -> Option<PlayerSnapshot> {
        let &entity = self.ecs.resource::<EntityRegistry>().players.get(&uuid)?;
        let entity_id = self.ecs.get::<NetworkEntityId>(entity)?.0;
        let profile = self.ecs.get::<PlayerProfile>(entity)?;
        let pos = *self.ecs.get::<Position>(entity)?;
        let rot = *self.ecs.get::<Rotation>(entity)?;
        let movement = *self.ecs.get::<MovementState>(entity)?;
        Some(PlayerSnapshot {
            entity_id,
            uuid,
            name: profile.name.clone(),
            game_mode: profile.game_mode,
            position: pos.0,
            yaw: rot.yaw,
            pitch: rot.pitch,
            on_ground: movement.on_ground,
            pose: entity_pose(pos, rot, movement),
            respawn_point: profile.respawn_point,
        })
    }

    /// Clone a player's current authoritative inventory (e.g. across Play reconfiguration).
    pub fn player_inventory(&self, uuid: Uuid) -> Option<Inventory> {
        let &entity = self.ecs.resource::<EntityRegistry>().players.get(&uuid)?;
        self.ecs.get::<PlayerInventory>(entity).map(|i| i.0.clone())
    }

    /// Snapshot all living mobs for inspection/testing.
    pub fn mob_snapshots(&mut self) -> Vec<crate::world::SavedMob> {
        snapshot_mobs(&mut self.ecs)
    }

    /// Snapshot living mobs grouped by chunk for `/save-all` and shutdown:
    /// covers active entity chunks (including emptied ones) without overwriting
    /// unloaded chunks on disk.
    pub fn active_chunk_mob_snapshots(&mut self) -> Vec<([i32; 2], Vec<crate::world::SavedMob>)> {
        active_chunk_mob_snapshots(&mut self.ecs)
    }
}
