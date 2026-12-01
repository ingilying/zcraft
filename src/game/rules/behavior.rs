//! Vanilla-26.3-aligned `BlockBehavior` and `ItemBehavior` operating directly on
//! `ServerLevel<'w>` (a thin 1-field facade over `&mut bevy_ecs::World`) and
//! `player: Entity` — mirroring vanilla `(ServerLevel, ServerPlayer, InteractionHand)`.
//!
//! Behaviors have unrestricted access to the entire ECS world (any entity, any
//! component, entity spawning, terrain/clock/weather, direct packet routing)
//! and return only vanilla's `InteractionResult` control-flow outcome.
use super::{Hand, Item, ItemStack, armor_stats, block_by_state, containers, registry};
use crate::{
    game::{
        components::{
            EatingState, EntityUuid, Health, Hunger, PlayerActivity, PlayerContainer,
            PlayerInventory, PlayerProfile, Position, Rotation, eat_food, player_eye_position,
        },
        events::SpawnDropMsg,
        io::{ContainerKind, GameOutput, OpenContainer},
        resources::{ChestViewers, DirtyInventories, OutputQueue, TickClock, VoxelWorld},
    },
    protocol::{
        Clientbound,
        packets::{
            play::{GameEvent, SoundSource, TimeUpdate},
            play_blocks::{InventoryContent, OpenScreen},
            play_chat::SystemChat,
        },
    },
    world::{
        BlockPos, DAY_LENGTH, FluidClip, WeatherEvent, World as VoxelTerrain, look_direction,
    },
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

/// Vanilla 26.3 interaction control-flow outcome (`net.minecraft.world.InteractionResult`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionResult {
    /// Action succeeded and consumed the interaction (client-predicted swing).
    Success,
    /// Action succeeded on the server without triggering a client swing.
    Consume,
    /// `use_item_on` did not handle the interaction; fall through to `use_without_item`
    /// when invoked with the main hand (mirrors `InteractionResult.TRY_WITH_EMPTY_HAND`).
    TryEmptyHand,
    /// Action did not apply; continue down the interaction chain (e.g. `item.use_on` / block placement).
    Pass,
    /// Action was explicitly rejected/blocked; stop the interaction chain without falling through.
    Fail,
}

impl InteractionResult {
    /// Mirrors `InteractionResult.consumesAction()`.
    pub const fn consumes_action(self) -> bool {
        matches!(self, Self::Success | Self::Consume)
    }

    /// True when the interaction chain should stop immediately (either consumed or explicitly failed).
    pub const fn stops_fallback(self) -> bool {
        matches!(self, Self::Success | Self::Consume | Self::Fail)
    }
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
            self.0.resource_mut::<OutputQueue>().push(GameOutput::WorldMutated {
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
        self.0.resource_mut::<OutputQueue>().broadcast_global(TimeUpdate {
            world_age: time.world_age,
            time_of_day: time.day_time,
        });
    }

    /// Immediately clear active rain/thunder for `duration_ticks` and broadcast weather packets.
    pub fn clear_weather(&mut self, duration_ticks: u32) {
        let events = self.terrain().set_weather(false, false, duration_ticks);
        let mut out = self.0.resource_mut::<OutputQueue>();
        for event in events {
            out.broadcast_global(encode_weather_packet(event));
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

    /// Queue an item drop spawn immediately.
    pub fn spawn_drop(&mut self, msg: SpawnDropMsg) {
        self.0.resource_mut::<Messages<SpawnDropMsg>>().write(msg);
    }

    /// Scatter an item stack at `player`'s feet.
    pub fn drop_at_player(&mut self, player: Entity, stack: ItemStack) {
        let Some(pos) = self.0.get::<Position>(player).map(|p| p.0) else {
            return;
        };
        self.spawn_drop(SpawnDropMsg::scatter([pos[0], pos[1] + 0.5, pos[2]], stack, 10));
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
                Some(rep) => inv.0.replace_hand_one(hand, rep),
                None => {
                    let _ = inv.0.drop_hand(hand, false);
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
                out.send_to(
                    uuid,
                    OpenScreen {
                        window_id: i32::from(window_id),
                        menu_type: 12,
                        title: "Crafting".into(),
                    },
                );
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
                let props = [
                    furnace.burn_time as i16,
                    furnace.burn_total as i16,
                    furnace.cook_time as i16,
                    furnace.cook_total as i16,
                ];
                let mut out = self.0.resource_mut::<OutputQueue>();
                out.send_to(
                    uuid,
                    OpenScreen {
                        window_id: i32::from(window_id),
                        menu_type: 14,
                        title: "Furnace".into(),
                    },
                );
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
                out.send_to(
                    uuid,
                    OpenScreen {
                        window_id: i32::from(window_id),
                        menu_type: 2,
                        title: "Chest".into(),
                    },
                );
                out.send_to(
                    uuid,
                    InventoryContent::container(window_id, 0, slots, inv.carried()),
                );
                true
            }
        }
    }
}

pub(crate) fn encode_weather_packet(event: WeatherEvent) -> Clientbound {
    match event {
        WeatherEvent::StartRaining => GameEvent::start_raining().into(),
        WeatherEvent::StopRaining => GameEvent::stop_raining().into(),
        WeatherEvent::RainLevel(level) => GameEvent::rain_level(level).into(),
        WeatherEvent::ThunderLevel(level) => GameEvent::thunder_level(level).into(),
    }
}

/// Polymorphic behavior for a Minecraft block type (mirrors vanilla `BlockBehaviour`).
pub trait BlockBehavior: Send + Sync {
    /// Handle right-clicking this block with an item (`BlockBehaviour.useItemOn`).
    /// Defaults to `InteractionResult::TryEmptyHand`, allowing fallback to `use_without_item`.
    #[allow(clippy::too_many_arguments)]
    fn use_item_on(
        &self,
        level: &mut ServerLevel<'_>,
        player: Entity,
        pos: BlockPos,
        state: i32,
        hand: Hand,
        stack: Option<ItemStack>,
        face: i32,
        hit: [f32; 3],
    ) -> InteractionResult {
        let _ = (level, player, pos, state, hand, stack, face, hit);
        InteractionResult::TryEmptyHand
    }

    /// Handle right-clicking this block without an item (`BlockBehaviour.useWithoutItem`).
    fn use_without_item(
        &self,
        level: &mut ServerLevel<'_>,
        player: Entity,
        pos: BlockPos,
        state: i32,
    ) -> InteractionResult {
        let _ = (level, player, pos, state);
        InteractionResult::Pass
    }

    /// Extra items to drop from block-entity storage when this block is broken.
    fn container_drops(&self, world: &VoxelTerrain, pos: BlockPos) -> Vec<ItemStack> {
        let _ = (world, pos);
        Vec::new()
    }

    /// Whether this block falls under gravity when unsupported below (sand, gravel, anvils, concrete powder).
    fn falls_with_gravity(&self) -> bool {
        false
    }
}

struct DefaultBlock;
impl BlockBehavior for DefaultBlock {}

struct CraftingTableBlock;
impl BlockBehavior for CraftingTableBlock {
    fn use_without_item(
        &self,
        level: &mut ServerLevel<'_>,
        player: Entity,
        _pos: BlockPos,
        _state: i32,
    ) -> InteractionResult {
        level.open_screen(player, ContainerScreen::CraftingTable);
        InteractionResult::Success
    }
}

struct ChestBlock;
impl BlockBehavior for ChestBlock {
    fn use_without_item(
        &self,
        level: &mut ServerLevel<'_>,
        player: Entity,
        pos: BlockPos,
        _state: i32,
    ) -> InteractionResult {
        let above = BlockPos([pos.0[0], pos.0[1] + 1, pos.0[2]]);
        let blocked = above.valid()
            && block_by_state(level.terrain().block_at(above))
                .is_some_and(|d| d.collision && d.light_block == 15);
        if blocked || !level.open_screen(player, ContainerScreen::Chest(pos)) {
            InteractionResult::Pass
        } else {
            InteractionResult::Success
        }
    }

    fn container_drops(&self, world: &VoxelTerrain, pos: BlockPos) -> Vec<ItemStack> {
        world
            .chest_items(pos)
            .map(|items| items.into_iter().flatten().collect())
            .unwrap_or_default()
    }
}

struct FurnaceBlock;
impl BlockBehavior for FurnaceBlock {
    fn use_without_item(
        &self,
        level: &mut ServerLevel<'_>,
        player: Entity,
        pos: BlockPos,
        _state: i32,
    ) -> InteractionResult {
        if level.open_screen(player, ContainerScreen::Furnace(pos)) {
            InteractionResult::Success
        } else {
            InteractionResult::Pass
        }
    }

    fn container_drops(&self, world: &VoxelTerrain, pos: BlockPos) -> Vec<ItemStack> {
        world
            .furnace_data(pos)
            .map(|f| f.slots().into_iter().flatten().collect())
            .unwrap_or_default()
    }
}

struct ToggleOpenBlock;
impl BlockBehavior for ToggleOpenBlock {
    fn use_without_item(
        &self,
        level: &mut ServerLevel<'_>,
        _player: Entity,
        pos: BlockPos,
        state: i32,
    ) -> InteractionResult {
        let Some((next, now_open, sound_id)) = toggle_open_property(state) else {
            return InteractionResult::Pass;
        };
        level.set_block(pos, next);
        if let Some(other) = super::paired_block_pos(pos, state)
            && other.valid()
            && let Some((other_next, _, _)) = toggle_open_property(level.terrain().block_at(other))
        {
            level.set_block(other, other_next);
        }
        level.play_sound(
            sound_id,
            SoundSource::Blocks,
            [
                f64::from(pos.0[0]) + 0.5,
                f64::from(pos.0[1]) + 0.5,
                f64::from(pos.0[2]) + 0.5,
            ],
            1.0,
            if now_open { 1.0 } else { 0.95 },
        );
        InteractionResult::Success
    }
}

struct BedBlock;
impl BlockBehavior for BedBlock {
    fn use_without_item(
        &self,
        level: &mut ServerLevel<'_>,
        player: Entity,
        pos: BlockPos,
        _state: i32,
    ) -> InteractionResult {
        let updated_spawn = if let Some(mut profile) = level.get_mut::<PlayerProfile>(player)
            && profile.respawn_point != Some(pos)
        {
            profile.respawn_point = Some(pos);
            true
        } else {
            false
        };
        if updated_spawn {
            level.send_message(player, "Respawn point set");
        }
        let terrain = level.terrain();
        let day_time = terrain.time().day_time;
        let time_of_day = day_time.rem_euclid(DAY_LENGTH);
        let weather = terrain.weather();
        let can_sleep = (12_541..=23_458).contains(&time_of_day) || weather.thundering;
        if can_sleep {
            level.set_day_time(day_time - time_of_day + DAY_LENGTH);
            if weather.raining || weather.thundering {
                level.clear_weather(12_000);
            }
            level.broadcast_chat("Sleeping through this night");
        } else {
            level.send_message(player, "You can sleep only at night or during thunderstorms");
        }
        InteractionResult::Success
    }
}

struct FallingBlock;
impl BlockBehavior for FallingBlock {
    fn falls_with_gravity(&self) -> bool {
        true
    }
}

fn toggle_open_property(state: i32) -> Option<(i32, bool, &'static str)> {
    let reg = registry();
    let (_, def, sdef) = reg.state_by_id(state)?;
    let current = sdef.properties.get("open")?.as_str();
    let now_open = current != "true";
    let next_val = if now_open { "true" } else { "false" };
    let mut props: std::collections::BTreeMap<String, String> = sdef
        .properties
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    props.insert("open".into(), next_val.into());
    let next_state = reg.resolve_state(&def.name, &props)?;
    let path = def.name.strip_prefix("minecraft:").unwrap_or(&def.name);
    let sound = if path.ends_with("_trapdoor") {
        if now_open {
            "minecraft:block.wooden_trapdoor.open"
        } else {
            "minecraft:block.wooden_trapdoor.close"
        }
    } else if path.ends_with("_fence_gate") {
        if now_open {
            "minecraft:block.fence_gate.open"
        } else {
            "minecraft:block.fence_gate.close"
        }
    } else if now_open {
        "minecraft:block.wooden_door.open"
    } else {
        "minecraft:block.wooden_door.close"
    };
    Some((next_state, now_open, sound))
}

static DEFAULT_BLOCK: DefaultBlock = DefaultBlock;
static CRAFTING_TABLE_BLOCK: CraftingTableBlock = CraftingTableBlock;
static CHEST_BLOCK: ChestBlock = ChestBlock;
static FURNACE_BLOCK: FurnaceBlock = FurnaceBlock;
static TOGGLE_OPEN_BLOCK: ToggleOpenBlock = ToggleOpenBlock;
static BED_BLOCK: BedBlock = BedBlock;
static FALLING_BLOCK: FallingBlock = FallingBlock;

/// Resolve the unified `BlockBehavior` for a block state ID.
pub fn block_behavior(state: i32) -> &'static dyn BlockBehavior {
    let Some((_, def, _)) = registry().state_by_id(state) else {
        return &DEFAULT_BLOCK;
    };
    let path = def.name.strip_prefix("minecraft:").unwrap_or(&def.name);
    match path {
        "crafting_table" => &CRAFTING_TABLE_BLOCK,
        "chest" | "trapped_chest" => &CHEST_BLOCK,
        "furnace" => &FURNACE_BLOCK,
        "iron_door" | "iron_trapdoor" => &DEFAULT_BLOCK,
        "sand" | "red_sand" | "gravel" | "suspicious_sand" | "suspicious_gravel" | "anvil"
        | "chipped_anvil" | "damaged_anvil" | "dragon_egg" => &FALLING_BLOCK,
        _ if path.ends_with("_concrete_powder") => &FALLING_BLOCK,
        _ if path.ends_with("_door")
            || path.ends_with("_trapdoor")
            || path.ends_with("_fence_gate") =>
        {
            &TOGGLE_OPEN_BLOCK
        }
        _ if path.ends_with("_bed") => &BED_BLOCK,
        _ => &DEFAULT_BLOCK,
    }
}

/// Polymorphic behavior for a Minecraft item type (mirrors vanilla `Item.useOn` / `Item.use` / `Item.finishUsingItem`).
pub trait ItemBehavior: Send + Sync {
    /// Handle right-clicking a block face with this item after block interaction did not consume it (`Item.useOn`).
    #[allow(clippy::too_many_arguments)]
    fn use_on(
        &self,
        level: &mut ServerLevel<'_>,
        player: Entity,
        pos: BlockPos,
        face: i32,
        hand: Hand,
        stack: ItemStack,
        hit: [f32; 3],
    ) -> InteractionResult {
        let _ = (level, player, pos, face, hand, stack, hit);
        InteractionResult::Pass
    }

    /// Handle right-clicking with this item in general / air (`Item.use`).
    fn use_item(
        &self,
        level: &mut ServerLevel<'_>,
        player: Entity,
        hand: Hand,
        stack: ItemStack,
    ) -> InteractionResult {
        let _ = (level, player, hand, stack);
        InteractionResult::Pass
    }

    /// Apply effect when continuous use completes (`Item.finishUsingItem`).
    /// Returns `true` if the item was consumed and player state changed.
    fn on_finish_use(
        &self,
        profile: &PlayerProfile,
        health: &Health,
        hunger: &mut Hunger,
        stack: ItemStack,
    ) -> bool {
        let _ = (profile, health, hunger, stack);
        false
    }
}

struct DefaultItem;
impl ItemBehavior for DefaultItem {}

struct FoodItem;
impl ItemBehavior for FoodItem {
    fn use_item(
        &self,
        level: &mut ServerLevel<'_>,
        player: Entity,
        hand: Hand,
        stack: ItemStack,
    ) -> InteractionResult {
        let can_eat = level
            .get::<PlayerProfile>(player)
            .is_some_and(PlayerProfile::is_survival)
            && level.get::<Health>(player).is_some_and(|h| !h.dead);
        if !can_eat {
            return InteractionResult::Pass;
        }
        let Some(props) = stack.definition().components.food else {
            return InteractionResult::Pass;
        };
        let food = level.get::<Hunger>(player).map_or(20, |h| h.food);
        if props.always_edible || food < 20 {
            let tick = level.tick();
            if let Some(mut activity) = level.get_mut::<PlayerActivity>(player) {
                activity.eating = Some(EatingState {
                    hand,
                    item: stack.item,
                    start_tick: tick,
                    required_ticks: props.eat_ticks,
                });
                return InteractionResult::Consume;
            }
        }
        InteractionResult::Pass
    }

    fn on_finish_use(
        &self,
        profile: &PlayerProfile,
        health: &Health,
        hunger: &mut Hunger,
        stack: ItemStack,
    ) -> bool {
        if !profile.is_survival() || health.dead {
            return false;
        }
        let Some(props) = stack.definition().components.food else {
            return false;
        };
        if !props.always_edible && hunger.food >= 20 {
            return false;
        }
        eat_food(hunger, props);
        true
    }
}

struct BucketItem;
impl ItemBehavior for BucketItem {
    fn use_item(
        &self,
        level: &mut ServerLevel<'_>,
        player: Entity,
        hand: Hand,
        stack: ItemStack,
    ) -> InteractionResult {
        let Some(profile) = level.get::<PlayerProfile>(player) else {
            return InteractionResult::Pass;
        };
        if !profile.can_interact() || level.get::<Health>(player).is_none_or(|h| h.dead) {
            return InteractionResult::Pass;
        }
        let reach = if profile.is_survival() { 5.0 } else { 5.5 };
        let Some(&position) = level.get::<Position>(player) else {
            return InteractionResult::Pass;
        };
        let Some(&rotation) = level.get::<Rotation>(player) else {
            return InteractionResult::Pass;
        };
        let eye = player_eye_position(position);
        let dir = look_direction(rotation.yaw, rotation.pitch);
        let terrain = level.terrain();

        let action: Option<(BlockPos, i32, Item, &'static str)> = match stack.item.name() {
            "minecraft:bucket" => {
                let Some(hit) = terrain.raycast_blocks(eye, dir, reach, FluidClip::SourceOnly)
                else {
                    return InteractionResult::Pass;
                };
                let pos = hit.pos;
                let state = terrain.block_at(pos);
                let Some((_, bdef, sdef)) = registry().state_by_id(state) else {
                    return InteractionResult::Pass;
                };
                if bdef.name == "minecraft:water"
                    && sdef.properties.get("level").map(String::as_str) == Some("0")
                {
                    Item::by_name("water_bucket")
                        .map(|wb| (pos, super::AIR_STATE, wb, "minecraft:item.bucket.fill"))
                } else if bdef.name == "minecraft:lava"
                    && sdef.properties.get("level").map(String::as_str) == Some("0")
                {
                    Item::by_name("lava_bucket")
                        .map(|lb| (pos, super::AIR_STATE, lb, "minecraft:item.bucket.fill_lava"))
                } else if sdef.properties.get("waterlogged").map(String::as_str) == Some("true")
                    && let Some(unlogged) = set_waterlogged_property(state, false)
                {
                    Item::by_name("water_bucket")
                        .map(|wb| (pos, unlogged, wb, "minecraft:item.bucket.fill"))
                } else {
                    None
                }
            }
            "minecraft:water_bucket" => {
                let Some(hit) = terrain.raycast_blocks(eye, dir, reach, FluidClip::None) else {
                    return InteractionResult::Pass;
                };
                let (hit_pos, normal) = (hit.pos, hit.normal);
                let Some(empty) = Item::by_name("bucket") else {
                    return InteractionResult::Pass;
                };
                let hit_state = terrain.block_at(hit_pos);
                if let Some((_, _, sdef)) = registry().state_by_id(hit_state)
                    && sdef.properties.get("waterlogged").map(String::as_str) == Some("false")
                    && let Some(logged) = set_waterlogged_property(hit_state, true)
                {
                    Some((hit_pos, logged, empty, "minecraft:item.bucket.empty"))
                } else {
                    let target = BlockPos([
                        hit_pos.0[0] + normal[0],
                        hit_pos.0[1] + normal[1],
                        hit_pos.0[2] + normal[2],
                    ]);
                    if target.valid()
                        && block_by_state(terrain.block_at(target))
                            .is_some_and(|d| d.air || d.replaceable)
                    {
                        super::block_by_name("water").map(|w| {
                            (target, w.default_state, empty, "minecraft:item.bucket.empty")
                        })
                    } else {
                        None
                    }
                }
            }
            "minecraft:lava_bucket" => {
                let Some(hit) = terrain.raycast_blocks(eye, dir, reach, FluidClip::None) else {
                    return InteractionResult::Pass;
                };
                let (hit_pos, normal) = (hit.pos, hit.normal);
                let Some(empty) = Item::by_name("bucket") else {
                    return InteractionResult::Pass;
                };
                let target = BlockPos([
                    hit_pos.0[0] + normal[0],
                    hit_pos.0[1] + normal[1],
                    hit_pos.0[2] + normal[2],
                ]);
                if target.valid()
                    && block_by_state(terrain.block_at(target))
                        .is_some_and(|d| d.air || d.replaceable)
                {
                    super::block_by_name("lava").map(|l| {
                        (
                            target,
                            l.default_state,
                            empty,
                            "minecraft:item.bucket.empty_lava",
                        )
                    })
                } else {
                    None
                }
            }
            _ => None,
        };

        let Some((pos, new_state, result_item, sound_id)) = action else {
            return InteractionResult::Pass;
        };
        if !level.set_block(pos, new_state) {
            return InteractionResult::Pass;
        }
        level.play_sound(
            sound_id,
            SoundSource::Blocks,
            [
                f64::from(pos.0[0]) + 0.5,
                f64::from(pos.0[1]) + 0.5,
                f64::from(pos.0[2]) + 0.5,
            ],
            1.0,
            1.0,
        );
        level.consume_or_transform_hand(player, hand, ItemStack::new(result_item, 1));
        InteractionResult::Success
    }
}

fn set_waterlogged_property(state: i32, waterlogged: bool) -> Option<i32> {
    let reg = registry();
    let (_, def, sdef) = reg.state_by_id(state)?;
    if !sdef.properties.contains_key("waterlogged") {
        return None;
    }
    let mut props: std::collections::BTreeMap<String, String> = sdef
        .properties
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    props.insert(
        "waterlogged".into(),
        if waterlogged { "true" } else { "false" }.into(),
    );
    reg.resolve_state(&def.name, &props)
}

struct ArmorItem;
impl ItemBehavior for ArmorItem {
    fn use_item(
        &self,
        level: &mut ServerLevel<'_>,
        player: Entity,
        hand: Hand,
        stack: ItemStack,
    ) -> InteractionResult {
        if !level
            .get::<PlayerProfile>(player)
            .is_some_and(PlayerProfile::can_interact)
            || level.get::<Health>(player).is_none_or(|h| h.dead)
        {
            return InteractionResult::Pass;
        }
        let Some(stats) = armor_stats(stack.item) else {
            return InteractionResult::Pass;
        };
        let equipped = level
            .get_mut::<PlayerInventory>(player)
            .is_some_and(|mut inv| inv.0.equip_armor_from_hand(hand, stats.slot));
        if !equipped {
            return InteractionResult::Pass;
        }
        level.mark_inventory_dirty(player);
        let pos = level
            .get::<Position>(player)
            .map_or([0.0; 3], |p| p.0);
        level.play_sound(stats.equip_sound, SoundSource::Players, pos, 1.0, 1.0);
        InteractionResult::Success
    }
}

static DEFAULT_ITEM: DefaultItem = DefaultItem;
static FOOD_ITEM: FoodItem = FoodItem;
static BUCKET_ITEM: BucketItem = BucketItem;
static ARMOR_ITEM: ArmorItem = ArmorItem;

/// Resolve the unified `ItemBehavior` for an `Item` (data-driven via `ItemComponents`).
pub fn item_behavior(item: Item) -> &'static dyn ItemBehavior {
    if item.definition().components.food.is_some() {
        &FOOD_ITEM
    } else if matches!(
        item.name(),
        "minecraft:bucket" | "minecraft:water_bucket" | "minecraft:lava_bucket"
    ) {
        &BUCKET_ITEM
    } else if armor_stats(item).is_some() {
        &ARMOR_ITEM
    } else {
        &DEFAULT_ITEM
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::GameMode,
        game::{
            Player,
            components::tick_hunger_and_regen,
            events::init_messages,
            resources::{EntityIdAllocator, EntityRegistry},
            systems::lifecycle::apply_player_join,
        },
        protocol::packets::play::SoundEffect,
        world,
    };

    fn test_level(mode: GameMode) -> (EcsWorld, Arc<VoxelTerrain>, Entity) {
        let terrain = Arc::new(VoxelTerrain::new());
        let mut ecs = EcsWorld::new();
        ecs.insert_resource(VoxelWorld(terrain.clone()));
        ecs.insert_resource(EntityRegistry::new(Arc::new(EntityIdAllocator::default())));
        ecs.insert_resource(ChestViewers::default());
        ecs.insert_resource(TickClock::default());
        ecs.insert_resource(OutputQueue::default());
        ecs.insert_resource(DirtyInventories::default());
        init_messages(&mut ecs);

        let uuid = Uuid::from_u128(1);
        let player = Player::at_spawn(1, uuid, "Steve".into(), mode);
        apply_player_join(&mut ecs, Box::new(player), Box::default());
        let entity = ecs.resource::<EntityRegistry>().players[&uuid];
        (ecs, terrain, entity)
    }

    #[test]
    fn food_item_behavior_and_hunger_regen_match_vanilla() {
        let (mut ecs, _world, player) = test_level(GameMode::Survival);
        {
            let mut hunger = ecs.get_mut::<Hunger>(player).unwrap();
            hunger.food = 10;
            hunger.saturation = 0.0;
            ecs.get_mut::<Health>(player).unwrap().current = 14.0;
        }

        let steak = Item::by_name("cooked_beef").unwrap();
        let stack = ItemStack::new(steak, 1).unwrap();
        let res = item_behavior(steak).use_item(&mut ServerLevel(&mut ecs), player, Hand::Main, stack);
        assert!(res.consumes_action());
        assert!(matches!(
            ecs.get::<PlayerActivity>(player).unwrap().eating,
            Some(EatingState {
                hand: Hand::Main,
                item,
                required_ticks: 32,
                ..
            }) if item == steak
        ));

        let profile = ecs.get::<PlayerProfile>(player).unwrap().clone();
        let mut health = *ecs.get::<Health>(player).unwrap();
        let mut hunger = *ecs.get::<Hunger>(player).unwrap();
        assert!(item_behavior(steak).on_finish_use(&profile, &health, &mut hunger, stack));
        assert_eq!(hunger.food, 18);
        assert!((hunger.saturation - 12.8).abs() < 0.01);

        // Slow natural regen at food >= 18 heals +1 HP after 80 ticks.
        let mut changed = false;
        let mut starved = false;
        for _ in 0..80 {
            let (c, s) = tick_hunger_and_regen(&mut health, &mut hunger);
            changed |= c;
            starved |= s;
        }
        assert!(changed && !starved);
        assert_eq!(health.current, 15.0);

        // Starvation at food == 0 hurts down to 1.0 HP on Normal difficulty.
        hunger.food = 0;
        hunger.saturation = 0.0;
        health.current = 2.0;
        let mut changed = false;
        let mut starved = false;
        for _ in 0..80 {
            let (c, s) = tick_hunger_and_regen(&mut health, &mut hunger);
            changed |= c;
            starved |= s;
        }
        assert!(changed && starved);
        assert_eq!(health.current, 1.0);
    }

    #[test]
    fn block_behavior_dispatches_crafting_table_chest_furnace_doors_and_bed() {
        let (mut ecs, world, player) = test_level(GameMode::Survival);
        let pos = BlockPos([2, 64, 2]);
        let table = crate::game::block_by_name("crafting_table")
            .unwrap()
            .default_state;
        world.set_block(pos, table);
        let res = block_behavior(table).use_without_item(
            &mut ServerLevel(&mut ecs),
            player,
            pos,
            table,
        );
        assert_eq!(res, InteractionResult::Success);
        assert!(matches!(
            ecs.get::<PlayerContainer>(player).unwrap().open.as_ref().map(|o| &o.kind),
            Some(ContainerKind::CraftingTable { .. })
        ));

        let furnace = crate::game::block_by_name("furnace").unwrap().default_state;
        world.set_block(pos, furnace);
        let res = block_behavior(furnace).use_without_item(
            &mut ServerLevel(&mut ecs),
            player,
            pos,
            furnace,
        );
        assert_eq!(res, InteractionResult::Success);
        assert!(matches!(
            ecs.get::<PlayerContainer>(player).unwrap().open.as_ref().map(|o| &o.kind),
            Some(ContainerKind::Furnace(fpos)) if *fpos == pos
        ));

        // Two-block wooden door mutates BOTH lower and upper halves directly in `world`.
        let mut lower_p = std::collections::BTreeMap::new();
        lower_p.insert("half".into(), "lower".into());
        lower_p.insert("open".into(), "false".into());
        let mut upper_p = std::collections::BTreeMap::new();
        upper_p.insert("half".into(), "upper".into());
        upper_p.insert("open".into(), "false".into());
        let lower = registry()
            .resolve_state("minecraft:oak_door", &lower_p)
            .unwrap();
        let upper = registry()
            .resolve_state("minecraft:oak_door", &upper_p)
            .unwrap();
        let pos_up = BlockPos([pos.0[0], pos.0[1] + 1, pos.0[2]]);
        world.set_block(pos, lower);
        world.set_block(pos_up, upper);
        let res = block_behavior(lower).use_without_item(
            &mut ServerLevel(&mut ecs),
            player,
            pos,
            lower,
        );
        assert_eq!(res, InteractionResult::Success);
        for check_pos in [pos, pos_up] {
            let st = world.block_at(check_pos);
            assert_eq!(
                registry()
                    .state_by_id(st)
                    .unwrap()
                    .2
                    .properties
                    .get("open")
                    .map(String::as_str),
                Some("true")
            );
        }

        // Iron door cannot be toggled by hand.
        let iron_door = crate::game::block_by_name("iron_door")
            .unwrap()
            .default_state;
        let res = block_behavior(iron_door).use_without_item(
            &mut ServerLevel(&mut ecs),
            player,
            pos,
            iron_door,
        );
        assert_eq!(res, InteractionResult::Pass);

        // Bed sets respawn point and directly advances world time to morning at night.
        let red_bed = crate::game::block_by_name("red_bed").unwrap().default_state;
        world.set_day_time(14_000);
        let res = block_behavior(red_bed).use_without_item(
            &mut ServerLevel(&mut ecs),
            player,
            pos,
            red_bed,
        );
        assert_eq!(res, InteractionResult::Success);
        assert_eq!(ecs.get::<PlayerProfile>(player).unwrap().respawn_point, Some(pos));
        assert_eq!(world.time().day_time, DAY_LENGTH);

        // Gravity blocks report falls_with_gravity() == true.
        let sand = crate::game::block_by_name("sand").unwrap().default_state;
        assert!(block_behavior(sand).falls_with_gravity());
        assert!(!block_behavior(table).falls_with_gravity());
    }

    #[test]
    fn bucket_item_places_and_scoops_water_directly_in_world() {
        let (mut ecs, world, player) = test_level(GameMode::Survival);
        *ecs.get_mut::<Position>(player).unwrap() = Position([world::SPAWN_X, 64.0, world::SPAWN_Z]);
        *ecs.get_mut::<Rotation>(player).unwrap() = Rotation {
            yaw: 0.0,
            pitch: 90.0,
        };

        let water_bucket = Item::by_name("water_bucket").unwrap();
        let bucket = Item::by_name("bucket").unwrap();
        let water_source = crate::game::block_by_name("water").unwrap().default_state;
        ecs.get_mut::<PlayerInventory>(player)
            .unwrap()
            .0
            .set_slot(36, ItemStack::new(water_bucket, 1));

        let place = item_behavior(water_bucket).use_item(
            &mut ServerLevel(&mut ecs),
            player,
            Hand::Main,
            ItemStack::new(water_bucket, 1).unwrap(),
        );
        assert_eq!(place, InteractionResult::Success);
        assert_eq!(world.block_at(BlockPos([8, 64, 8])), water_source);
        assert_eq!(
            ecs.get::<PlayerInventory>(player).unwrap().0.hand(Hand::Main),
            ItemStack::new(bucket, 1)
        );
        assert!(ecs.resource::<OutputQueue>().0.iter().any(|e| matches!(
            e,
            GameOutput::BroadcastToChunk { packet, .. }
                if matches!(packet.as_ref(), Clientbound::SoundEffect(SoundEffect { sound_id: "minecraft:item.bucket.empty", .. }))
        )));

        // Immediately scoop the water source back up — world already reflects the placed water!
        let scoop = item_behavior(bucket).use_item(
            &mut ServerLevel(&mut ecs),
            player,
            Hand::Main,
            ItemStack::new(bucket, 1).unwrap(),
        );
        assert_eq!(scoop, InteractionResult::Success);
        assert_eq!(world.block_at(BlockPos([8, 64, 8])), crate::game::AIR_STATE);
        assert_eq!(
            ecs.get::<PlayerInventory>(player).unwrap().0.hand(Hand::Main),
            ItemStack::new(water_bucket, 1)
        );
        assert!(ecs.resource::<OutputQueue>().0.iter().any(|e| matches!(
            e,
            GameOutput::BroadcastToChunk { packet, .. }
                if matches!(packet.as_ref(), Clientbound::SoundEffect(SoundEffect { sound_id: "minecraft:item.bucket.fill", .. }))
        )));
    }
}
