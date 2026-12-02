//! Vanilla-26.3-aligned `ServerLevel<'w>` facade over `&mut bevy_ecs::World`
//! and protocol-agnostic `ContainerScreen` descriptors.
//!
//! Derefs directly to `bevy_ecs::World`, so gameplay behaviors and systems can
//! inspect or mutate any entity, component, or resource while keeping common
//! world mutations and packet helpers concise.
use crate::{
    game::{
        DamageCause, Hand, ItemStack,
        components::{EntityUuid, PlayerContainer, PlayerInventory, PlayerProfile, Position},
        containers,
        events::SpawnDropMsg,
        io::{ContainerKind, GameOutput, OpenContainer},
        resources::{ChestViewers, DirtyInventories, OutputQueue, TickClock, VoxelWorld},
        systems::combat::{DamageOutcome, hurt_entity},
    },
    protocol::{
        Clientbound,
        packets::{
            play::{GameEvent, SoundSource, TimeUpdate},
            play_blocks::{InventoryContent, OpenScreen},
            play_chat::SystemChat,
        },
    },
    world::{BlockPos, World as VoxelTerrain},
};
use bevy_ecs::prelude::{Entity, Messages, World as EcsWorld};
use std::{
    ops::{Deref, DerefMut},
    sync::Arc,
};
use uuid::Uuid;

/// Protocol-agnostic container screen opened by a block or item interaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerScreen {
    Chest(BlockPos),
    CraftingTable,
    Furnace(BlockPos),
}

/// Thin 1-field ergonomic wrapper around `&mut bevy_ecs::World` (mirrors vanilla `ServerLevel`).
///
/// Derefs directly to `bevy_ecs::World`, so any behavior can inspect or mutate
/// any entity/component/resource, spawn new entities (projectiles, TNT, mobs),
/// or query nearby entities without expanding any intermediate context struct.
pub struct ServerLevel<'w>(pub &'w mut EcsWorld);

impl Deref for ServerLevel<'_> {
    type Target = EcsWorld;

    fn deref(&self) -> &Self::Target {
        self.0
    }
}

impl DerefMut for ServerLevel<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0
    }
}

impl ServerLevel<'_> {
    /// Shared handle to the voxel terrain, lighting, clock, and block-entity store.
    pub fn terrain(&self) -> Arc<VoxelTerrain> {
        self.0.resource::<VoxelWorld>().0.clone()
    }

    /// Current authoritative 20 TPS tick number.
    pub fn tick(&self) -> u64 {
        self.0.resource::<TickClock>().tick
    }

    /// Immediately mutate a block in the voxel world and emit `WorldMutated` if changed.
    pub fn set_block(&mut self, pos: BlockPos, state: i32) -> bool {
        let terrain = self.terrain();
        if let Some(mutation) = terrain.set_block(pos, state) {
            self.0
                .resource_mut::<OutputQueue>()
                .push(GameOutput::WorldMutated {
                    mutation,
                    ack: None,
                });
            true
        } else {
            false
        }
    }

    /// Immediately update world day time and broadcast `TimeUpdate`.
    pub fn set_day_time(&mut self, day_time: i64) {
        let time = self.terrain().set_day_time(day_time);
        self.0
            .resource_mut::<OutputQueue>()
            .broadcast_global(TimeUpdate::from(time));
    }

    /// Immediately clear active rain/thunder for `duration_ticks` and broadcast weather packets.
    pub fn clear_weather(&mut self, duration_ticks: u32) {
        let events = self.terrain().set_weather(false, false, duration_ticks);
        let mut out = self.0.resource_mut::<OutputQueue>();
        for event in events {
            out.broadcast_global(GameEvent::from(event));
        }
    }

    /// Send a protocol packet directly to one player.
    pub fn send_to(&mut self, uuid: Uuid, packet: impl Into<Clientbound>) {
        self.0.resource_mut::<OutputQueue>().send_to(uuid, packet);
    }

    /// Send a private system chat message to a player entity.
    pub fn send_message(&mut self, player: Entity, message: impl Into<String>) {
        if let Some(uuid) = self.0.get::<EntityUuid>(player).map(|u| u.0) {
            self.send_to(uuid, SystemChat(message.into()));
        }
    }

    /// Broadcast a system chat message to all online players.
    pub fn broadcast_chat(&mut self, message: impl Into<String>) {
        self.0
            .resource_mut::<OutputQueue>()
            .broadcast_chat(message);
    }

    /// Broadcast a positioned sound effect to nearby chunk watchers.
    pub fn play_sound(
        &mut self,
        sound_id: &'static str,
        source: SoundSource,
        position: [f64; 3],
        volume: f32,
        pitch: f32,
    ) {
        self.0
            .resource_mut::<OutputQueue>()
            .play_sound(sound_id, source, position, volume, pitch);
    }

    /// Broadcast a vanilla `LevelEvent` (particles/sound) at `pos`.
    pub fn level_event(&mut self, pos: BlockPos, event_id: i32, data: i32) {
        self.0
            .resource_mut::<OutputQueue>()
            .level_event(pos, event_id, data);
    }

    /// Resolve a damage event synchronously through the unified damage pipeline
    /// (mirrors vanilla `LivingEntity.hurtServer(ServerLevel, DamageSource, float)`).
    pub fn hurt(&mut self, target: Entity, amount: f32, cause: &DamageCause) -> DamageOutcome {
        hurt_entity(self, target, amount, cause)
    }

    /// Queue an item drop spawn immediately.
    pub fn spawn_drop(&mut self, msg: SpawnDropMsg) {
        self.0.resource_mut::<Messages<SpawnDropMsg>>().write(msg);
    }

    /// Scatter an item stack at `player`'s feet.
    pub fn drop_at_player(&mut self, player: Entity, stack: ItemStack) {
        let Some(pos) = self.0.get::<Position>(player).map(|p| p.0) else {
            return;
        };
        self.spawn_drop(SpawnDropMsg::scatter(
            [pos[0], pos[1] + 0.5, pos[2]],
            stack,
            10,
        ));
    }

    /// Mark `player`'s inventory dirty so `SyncOutputs` emits a coalesced `InventoryContent`.
    pub fn mark_inventory_dirty(&mut self, player: Entity) {
        if let Some(uuid) = self.0.get::<EntityUuid>(player).map(|u| u.0) {
            self.0.resource_mut::<DirtyInventories>().mark(uuid);
        }
    }

    /// Vanilla `ItemUtils.createFilledResult` / creative-aware single-item consumption:
    /// in Survival, consumes or transforms 1 item from `hand` (dropping overflow if full)
    /// and marks inventory dirty. Equipment diff is synced automatically at tick end.
    pub fn consume_or_transform_hand(
        &mut self,
        player: Entity,
        hand: Hand,
        replacement: Option<ItemStack>,
    ) {
        if !self
            .0
            .get::<PlayerProfile>(player)
            .is_some_and(PlayerProfile::is_survival)
        {
            return;
        }
        let overflow = if let Some(mut inv) = self.0.get_mut::<PlayerInventory>(player) {
            match replacement {
                Some(rep) => inv.replace_hand_one(hand, rep),
                None => {
                    let _ = inv.drop_hand(hand, false);
                    None
                }
            }
        } else {
            None
        };
        if let Some(stack) = overflow {
            self.drop_at_player(player, stack);
        }
        self.mark_inventory_dirty(player);
    }

    /// Open a container screen immediately for `player`, updating `PlayerContainer`,
    /// registering `ChestViewers`, and sending `OpenScreen` + `InventoryContent`.
    pub fn open_screen(&mut self, player: Entity, screen: ContainerScreen) -> bool {
        let Some(uuid) = self.0.get::<EntityUuid>(player).map(|u| u.0) else {
            return false;
        };
        let Some(inv) = self.0.get::<PlayerInventory>(player).map(|i| i.0.clone()) else {
            return false;
        };
        let terrain = self.terrain();

        match screen {
            ContainerScreen::CraftingTable => {
                let Some(mut container) = self.0.get_mut::<PlayerContainer>(player) else {
                    return false;
                };
                let window_id = container.allocate_window_id();
                container.open = Some(OpenContainer {
                    window_id,
                    kind: ContainerKind::CraftingTable {
                        grid: [None; 9],
                        output: None,
                    },
                    state_id: 0,
                });
                let slots = containers::crafting_table_slots(None, &[None; 9], &inv);
                let mut out = self.0.resource_mut::<OutputQueue>();
                out.send_to(uuid, OpenScreen::crafting_table(window_id));
                out.send_to(
                    uuid,
                    InventoryContent::container(window_id, 0, slots, inv.carried()),
                );
                true
            }
            ContainerScreen::Furnace(fpos) => {
                let Some(furnace) = terrain.furnace_data(fpos) else {
                    return false;
                };
                let Some(mut container) = self.0.get_mut::<PlayerContainer>(player) else {
                    return false;
                };
                let window_id = container.allocate_window_id();
                container.open = Some(OpenContainer {
                    window_id,
                    kind: ContainerKind::Furnace(fpos),
                    state_id: 0,
                });
                let _ = self.0.resource_mut::<ChestViewers>().open(fpos, uuid);
                let slots = containers::furnace_slots(&furnace, &inv);
                let props = furnace.window_properties();
                let mut out = self.0.resource_mut::<OutputQueue>();
                out.send_to(uuid, OpenScreen::furnace(window_id));
                out.send_to(
                    uuid,
                    InventoryContent::container(window_id, 0, slots, inv.carried()),
                );
                out.send_furnace_props(uuid, window_id, props);
                true
            }
            ContainerScreen::Chest(cpos) => {
                let Some(chest_items) = terrain.chest_items(cpos) else {
                    return false;
                };
                let Some(mut container) = self.0.get_mut::<PlayerContainer>(player) else {
                    return false;
                };
                let window_id = container.allocate_window_id();
                container.open = Some(OpenContainer {
                    window_id,
                    kind: ContainerKind::Chest(cpos),
                    state_id: 0,
                });
                let viewer_count = self.0.resource_mut::<ChestViewers>().open(cpos, uuid);
                let slots = containers::container_slots(&chest_items, &inv);
                let mut out = self.0.resource_mut::<OutputQueue>();
                out.chest_lid(cpos, viewer_count);
                out.send_to(uuid, OpenScreen::chest(window_id));
                out.send_to(
                    uuid,
                    InventoryContent::container(window_id, 0, slots, inv.carried()),
                );
                true
            }
        }
    }
}
