//! Direct-context `BlockBehavior` and `ItemBehavior` abstractions mirroring
//! vanilla 26.3 `BlockBehaviour.useItemOn` / `useWithoutItem` and
//! `Item.useOn` / `Item.use` / `Item.finishUsingItem`.
//!
//! Behaviors receive a direct mutable `UseContext` with full authority to mutate
//! world blocks, player state, containers, drops, sounds, and outputs immediately,
//! and return only vanilla's `InteractionResult` control-flow outcome.
use super::{Hand, Inventory, Item, ItemStack, armor_stats, block_by_state, containers, registry};
use crate::{
    game::{
        components::{
            EatingState, EnvironmentState, Experience, Health, Hunger, MovementState,
            PlayerActivity, PlayerContainer, PlayerProfile, Position, Rotation, eat_food,
            player_eye_position,
        },
        events::SpawnDropMsg,
        io::{ContainerKind, ContainerOpenSync, GameOutput, OpenContainer},
        resources::{ChestViewers, DirtyInventories, OutputQueue},
    },
    protocol::packets::play::SoundSource,
    world::{BlockPos, DAY_LENGTH, FluidClip, World, look_direction},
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
///
/// Behaviors mutate state directly through `UseContext`; the return value only
/// determines whether the interaction chain stops or falls through.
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

/// Direct mutable execution context passed to `BlockBehavior` and `ItemBehavior`.
///
/// Behaviors freely inspect and mutate the world, acting player components,
/// containers, item drops, and outbound sync events immediately — seeing their
/// own mutations right away with no intermediate effect-bag indirection.
pub struct UseContext<'a> {
    pub world: &'a World,
    pub uuid: Uuid,
    pub entity_id: i32,
    pub profile: &'a mut PlayerProfile,
    pub position: &'a mut Position,
    pub rotation: Rotation,
    pub movement: &'a mut MovementState,
    pub health: &'a mut Health,
    pub hunger: &'a mut Hunger,
    pub env: &'a mut EnvironmentState,
    pub xp: &'a mut Experience,
    pub activity: &'a mut PlayerActivity,
    pub inventory: &'a mut Inventory,
    pub container: &'a mut PlayerContainer,
    pub viewers: &'a mut ChestViewers,
    pub dirty_inventories: &'a mut DirtyInventories,
    pub out: &'a mut OutputQueue,
    on_drop: &'a mut dyn FnMut(SpawnDropMsg),
    pub tick: u64,
}

impl<'a> UseContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        world: &'a World,
        uuid: Uuid,
        entity_id: i32,
        profile: &'a mut PlayerProfile,
        position: &'a mut Position,
        rotation: Rotation,
        movement: &'a mut MovementState,
        health: &'a mut Health,
        hunger: &'a mut Hunger,
        env: &'a mut EnvironmentState,
        xp: &'a mut Experience,
        activity: &'a mut PlayerActivity,
        inventory: &'a mut Inventory,
        container: &'a mut PlayerContainer,
        viewers: &'a mut ChestViewers,
        dirty_inventories: &'a mut DirtyInventories,
        out: &'a mut OutputQueue,
        on_drop: &'a mut dyn FnMut(SpawnDropMsg),
        tick: u64,
    ) -> Self {
        Self {
            world,
            uuid,
            entity_id,
            profile,
            position,
            rotation,
            movement,
            health,
            hunger,
            env,
            xp,
            activity,
            inventory,
            container,
            viewers,
            dirty_inventories,
            out,
            on_drop,
            tick,
        }
    }

    /// Immediately mutate a block in the world and emit `WorldMutated` if changed.
    pub fn set_block(&mut self, pos: BlockPos, state: i32) -> bool {
        if let Some(mutation) = self.world.set_block(pos, state) {
            self.out.push(GameOutput::WorldMutated(mutation));
            true
        } else {
            false
        }
    }

    /// Immediately update world day time and broadcast `TimeUpdated`.
    pub fn set_day_time(&mut self, day_time: i64) {
        let time = self.world.set_day_time(day_time);
        self.out.push(GameOutput::TimeUpdated(time));
    }

    /// Immediately clear active rain/thunder for `duration_ticks` and broadcast `WeatherChanged`.
    pub fn clear_weather(&mut self, duration_ticks: u32) {
        for event in self.world.set_weather(false, false, duration_ticks) {
            self.out.push(GameOutput::WeatherChanged(event));
        }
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
        self.out.push(GameOutput::PlaySound {
            position,
            sound_id,
            source,
            volume,
            pitch,
        });
    }

    /// Broadcast a vanilla `LevelEvent` (particles/sound) at `pos`.
    pub fn level_event(&mut self, pos: BlockPos, event_id: i32, data: i32) {
        self.out.push(GameOutput::LevelEvent {
            pos,
            event_id,
            data,
        });
    }

    /// Send a private system message to the acting player.
    pub fn send_message(&mut self, message: impl Into<String>) {
        self.out.push(GameOutput::PlayerSystemMessage {
            uuid: self.uuid,
            message: message.into(),
        });
    }

    /// Broadcast a system message to all online players.
    pub fn broadcast_message(&mut self, message: impl Into<String>) {
        self.out
            .push(GameOutput::BroadcastSystemChat(message.into()));
    }

    /// Queue an item drop entity spawn immediately.
    pub fn spawn_drop(&mut self, msg: SpawnDropMsg) {
        (self.on_drop)(msg);
    }

    /// Scatter an overflow/dropped item stack at the acting player's position.
    pub fn drop_at_player(&mut self, stack: ItemStack) {
        let drop_pos = [
            self.position.0[0],
            self.position.0[1] + 0.5,
            self.position.0[2],
        ];
        self.spawn_drop(SpawnDropMsg::scatter(drop_pos, stack, 10));
    }

    /// Mark the acting player's inventory dirty and broadcast updated equipment to viewers.
    pub fn sync_inventory_and_equipment(&mut self) {
        self.dirty_inventories.mark(self.uuid);
        self.out.push(GameOutput::PlayerEquipmentChanged {
            uuid: self.uuid,
            entity_id: self.entity_id,
            main_hand: self.inventory.hand(Hand::Main),
            off_hand: self.inventory.hand(Hand::Off),
            armor: self.inventory.armor_equipment(),
        });
    }

    /// Push updated health/food/saturation to the acting player.
    pub fn sync_vitals(&mut self) {
        self.out.push(GameOutput::PlayerVitalsUpdated {
            uuid: self.uuid,
            health: self.health.current,
            food: self.hunger.food,
            saturation: self.hunger.saturation,
        });
    }

    /// Vanilla `ItemUtils.createFilledResult` / creative-aware single-item consumption:
    /// in Survival, consumes or transforms 1 item from `hand` (dropping overflow if full)
    /// and synchronizes inventory + equipment. No-op in Creative.
    pub fn consume_or_transform_hand(&mut self, hand: Hand, replacement: Option<ItemStack>) {
        if !self.profile.is_survival() {
            return;
        }
        match replacement {
            Some(rep) => {
                if let Some(overflow) = self.inventory.replace_hand_one(hand, rep) {
                    self.drop_at_player(overflow);
                }
            }
            None => {
                let _ = self.inventory.drop_hand(hand, false);
            }
        }
        self.sync_inventory_and_equipment();
    }

    /// Open a container screen immediately for the acting player (registering viewers
    /// and emitting `ChestLidUpdated` / `ContainerOpened`). Returns `false` if the backing
    /// block-entity storage no longer exists.
    pub fn open_screen(&mut self, screen: ContainerScreen) -> bool {
        match screen {
            ContainerScreen::CraftingTable => {
                let window_id = self.container.allocate_window_id();
                self.container.open = Some(OpenContainer {
                    window_id,
                    kind: ContainerKind::CraftingTable {
                        grid: [None; 9],
                        output: None,
                    },
                    state_id: 0,
                });
                let slots = containers::crafting_table_slots(None, &[None; 9], self.inventory);
                self.out.push(GameOutput::ContainerOpened {
                    uuid: self.uuid,
                    window_id,
                    screen: ContainerOpenSync::CraftingTable {
                        slots,
                        carried: self.inventory.carried(),
                    },
                });
                true
            }
            ContainerScreen::Furnace(fpos) => {
                let Some(furnace) = self.world.furnace_data(fpos) else {
                    return false;
                };
                let window_id = self.container.allocate_window_id();
                self.container.open = Some(OpenContainer {
                    window_id,
                    kind: ContainerKind::Furnace(fpos),
                    state_id: 0,
                });
                let _ = self.viewers.open(fpos, self.uuid);
                let slots = containers::furnace_slots(&furnace, self.inventory);
                let properties = [
                    furnace.burn_time as i16,
                    furnace.burn_total as i16,
                    furnace.cook_time as i16,
                    furnace.cook_total as i16,
                ];
                self.out.push(GameOutput::ContainerOpened {
                    uuid: self.uuid,
                    window_id,
                    screen: ContainerOpenSync::Furnace {
                        slots,
                        carried: self.inventory.carried(),
                        properties,
                    },
                });
                true
            }
            ContainerScreen::Chest(cpos) => {
                let Some(chest_items) = self.world.chest_items(cpos) else {
                    return false;
                };
                let window_id = self.container.allocate_window_id();
                self.container.open = Some(OpenContainer {
                    window_id,
                    kind: ContainerKind::Chest(cpos),
                    state_id: 0,
                });
                let viewer_count = self.viewers.open(cpos, self.uuid);
                let slots = containers::container_slots(&chest_items, self.inventory);
                self.out.push(GameOutput::ChestLidUpdated {
                    pos: cpos,
                    viewer_count,
                });
                self.out.push(GameOutput::ContainerOpened {
                    uuid: self.uuid,
                    window_id,
                    screen: ContainerOpenSync::Chest {
                        slots,
                        carried: self.inventory.carried(),
                    },
                });
                true
            }
        }
    }
}

/// Polymorphic behavior for a Minecraft block type (mirrors vanilla `BlockBehaviour`).
pub trait BlockBehavior: Send + Sync {
    /// Handle right-clicking this block with an item (`BlockBehaviour.useItemOn`).
    /// Defaults to `InteractionResult::TryEmptyHand`, allowing fallback to `use_without_item`.
    #[allow(clippy::too_many_arguments)]
    fn use_item_on(
        &self,
        ctx: &mut UseContext<'_>,
        pos: BlockPos,
        state: i32,
        hand: Hand,
        stack: Option<ItemStack>,
        face: i32,
        hit: [f32; 3],
    ) -> InteractionResult {
        let _ = (ctx, pos, state, hand, stack, face, hit);
        InteractionResult::TryEmptyHand
    }

    /// Handle right-clicking this block without an item (`BlockBehaviour.useWithoutItem`).
    fn use_without_item(
        &self,
        ctx: &mut UseContext<'_>,
        pos: BlockPos,
        state: i32,
    ) -> InteractionResult {
        let _ = (ctx, pos, state);
        InteractionResult::Pass
    }

    /// Extra items to drop from block-entity storage when this block is broken.
    fn container_drops(&self, world: &World, pos: BlockPos) -> Vec<ItemStack> {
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
        ctx: &mut UseContext<'_>,
        _pos: BlockPos,
        _state: i32,
    ) -> InteractionResult {
        ctx.open_screen(ContainerScreen::CraftingTable);
        InteractionResult::Success
    }
}

struct ChestBlock;
impl BlockBehavior for ChestBlock {
    fn use_without_item(
        &self,
        ctx: &mut UseContext<'_>,
        pos: BlockPos,
        _state: i32,
    ) -> InteractionResult {
        let above = BlockPos([pos.0[0], pos.0[1] + 1, pos.0[2]]);
        let blocked = above.valid()
            && block_by_state(ctx.world.block_at(above))
                .is_some_and(|d| d.collision && d.light_block == 15);
        if blocked || !ctx.open_screen(ContainerScreen::Chest(pos)) {
            InteractionResult::Pass
        } else {
            InteractionResult::Success
        }
    }

    fn container_drops(&self, world: &World, pos: BlockPos) -> Vec<ItemStack> {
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
        ctx: &mut UseContext<'_>,
        pos: BlockPos,
        _state: i32,
    ) -> InteractionResult {
        if ctx.open_screen(ContainerScreen::Furnace(pos)) {
            InteractionResult::Success
        } else {
            InteractionResult::Pass
        }
    }

    fn container_drops(&self, world: &World, pos: BlockPos) -> Vec<ItemStack> {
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
        ctx: &mut UseContext<'_>,
        pos: BlockPos,
        state: i32,
    ) -> InteractionResult {
        let Some((next, now_open, sound_id)) = toggle_open_property(state) else {
            return InteractionResult::Pass;
        };
        ctx.set_block(pos, next);
        if let Some(other) = super::paired_block_pos(pos, state)
            && other.valid()
            && let Some((other_next, _, _)) = toggle_open_property(ctx.world.block_at(other))
        {
            ctx.set_block(other, other_next);
        }
        ctx.play_sound(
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
        ctx: &mut UseContext<'_>,
        pos: BlockPos,
        _state: i32,
    ) -> InteractionResult {
        if ctx.profile.respawn_point != Some(pos) {
            ctx.profile.respawn_point = Some(pos);
            ctx.send_message("Respawn point set");
        }
        let day_time = ctx.world.time().day_time;
        let time_of_day = day_time.rem_euclid(DAY_LENGTH);
        let weather = ctx.world.weather();
        let can_sleep = (12_541..=23_458).contains(&time_of_day) || weather.thundering;
        if can_sleep {
            ctx.set_day_time(day_time - time_of_day + DAY_LENGTH);
            if weather.raining || weather.thundering {
                ctx.clear_weather(12_000);
            }
            ctx.broadcast_message("Sleeping through this night");
        } else {
            ctx.send_message("You can sleep only at night or during thunderstorms");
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
    fn use_on(
        &self,
        ctx: &mut UseContext<'_>,
        pos: BlockPos,
        face: i32,
        hand: Hand,
        stack: ItemStack,
        hit: [f32; 3],
    ) -> InteractionResult {
        let _ = (ctx, pos, face, hand, stack, hit);
        InteractionResult::Pass
    }

    /// Handle right-clicking with this item in general / air (`Item.use`).
    fn use_item(
        &self,
        ctx: &mut UseContext<'_>,
        hand: Hand,
        stack: ItemStack,
    ) -> InteractionResult {
        let _ = (ctx, hand, stack);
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
        ctx: &mut UseContext<'_>,
        hand: Hand,
        stack: ItemStack,
    ) -> InteractionResult {
        if !ctx.profile.is_survival() || ctx.health.dead {
            return InteractionResult::Pass;
        }
        let Some(props) = stack.definition().components.food else {
            return InteractionResult::Pass;
        };
        if props.always_edible || ctx.hunger.food < 20 {
            ctx.activity.eating = Some(EatingState {
                hand,
                item: stack.item,
                start_tick: ctx.tick,
                required_ticks: props.eat_ticks,
            });
            InteractionResult::Consume
        } else {
            InteractionResult::Pass
        }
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
        ctx: &mut UseContext<'_>,
        hand: Hand,
        stack: ItemStack,
    ) -> InteractionResult {
        if !ctx.profile.can_interact() || ctx.health.dead {
            return InteractionResult::Pass;
        }
        let reach = if ctx.profile.is_survival() { 5.0 } else { 5.5 };
        let eye = player_eye_position(*ctx.position);
        let dir = look_direction(ctx.rotation.yaw, ctx.rotation.pitch);
        let action: Option<(BlockPos, i32, Item, &'static str)> = match stack.item.name() {
            "minecraft:bucket" => {
                let Some(hit) = ctx
                    .world
                    .raycast_blocks(eye, dir, reach, FluidClip::SourceOnly)
                else {
                    return InteractionResult::Pass;
                };
                let pos = hit.pos;
                let state = ctx.world.block_at(pos);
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
                let Some(hit) = ctx.world.raycast_blocks(eye, dir, reach, FluidClip::None) else {
                    return InteractionResult::Pass;
                };
                let (hit_pos, normal) = (hit.pos, hit.normal);
                let Some(empty) = Item::by_name("bucket") else {
                    return InteractionResult::Pass;
                };
                let hit_state = ctx.world.block_at(hit_pos);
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
                        && block_by_state(ctx.world.block_at(target))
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
                let Some(hit) = ctx.world.raycast_blocks(eye, dir, reach, FluidClip::None) else {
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
                    && block_by_state(ctx.world.block_at(target))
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
        if !ctx.set_block(pos, new_state) {
            return InteractionResult::Pass;
        }
        ctx.play_sound(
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
        ctx.consume_or_transform_hand(hand, ItemStack::new(result_item, 1));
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
        ctx: &mut UseContext<'_>,
        hand: Hand,
        stack: ItemStack,
    ) -> InteractionResult {
        if !ctx.profile.can_interact() || ctx.health.dead {
            return InteractionResult::Pass;
        }
        let Some(stats) = armor_stats(stack.item) else {
            return InteractionResult::Pass;
        };
        if !ctx.inventory.equip_armor_from_hand(hand, stats.slot) {
            return InteractionResult::Pass;
        }
        ctx.sync_inventory_and_equipment();
        let pos = ctx.position.0;
        ctx.play_sound(stats.equip_sound, SoundSource::Players, pos, 1.0, 1.0);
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
    use crate::{config::GameMode, game::components::tick_hunger_and_regen, world};

    struct TestActor {
        uuid: Uuid,
        entity_id: i32,
        profile: PlayerProfile,
        position: Position,
        rotation: Rotation,
        movement: MovementState,
        health: Health,
        hunger: Hunger,
        env: EnvironmentState,
        xp: Experience,
        activity: PlayerActivity,
        inventory: Inventory,
        container: PlayerContainer,
        viewers: ChestViewers,
        dirty_inventories: DirtyInventories,
        out: OutputQueue,
        drops: Vec<SpawnDropMsg>,
    }

    impl TestActor {
        fn new(mode: GameMode) -> Self {
            Self {
                uuid: Uuid::from_u128(1),
                entity_id: 1,
                profile: PlayerProfile {
                    name: "Steve".into(),
                    game_mode: mode,
                    respawn_point: None,
                },
                position: Position([world::SPAWN_X, world::SPAWN_Y, world::SPAWN_Z]),
                rotation: Rotation::default(),
                movement: MovementState::default(),
                health: Health::default(),
                hunger: Hunger::default(),
                env: EnvironmentState::default(),
                xp: Experience::default(),
                activity: PlayerActivity::default(),
                inventory: Inventory::default(),
                container: PlayerContainer::default(),
                viewers: ChestViewers::default(),
                dirty_inventories: DirtyInventories::default(),
                out: OutputQueue::default(),
                drops: Vec::new(),
            }
        }

        fn run<R>(&mut self, world: &World, tick: u64, f: impl FnOnce(&mut UseContext<'_>) -> R) -> R {
            let drops = &mut self.drops;
            let mut drop_sink = |msg: SpawnDropMsg| drops.push(msg);
            let mut ctx = UseContext::new(
                world,
                self.uuid,
                self.entity_id,
                &mut self.profile,
                &mut self.position,
                self.rotation,
                &mut self.movement,
                &mut self.health,
                &mut self.hunger,
                &mut self.env,
                &mut self.xp,
                &mut self.activity,
                &mut self.inventory,
                &mut self.container,
                &mut self.viewers,
                &mut self.dirty_inventories,
                &mut self.out,
                &mut drop_sink,
                tick,
            );
            f(&mut ctx)
        }
    }

    #[test]
    fn food_item_behavior_and_hunger_regen_match_vanilla() {
        let world = World::new();
        let mut actor = TestActor::new(GameMode::Survival);
        actor.hunger.food = 10;
        actor.hunger.saturation = 0.0;
        actor.health.current = 14.0;

        let steak = Item::by_name("cooked_beef").unwrap();
        let stack = ItemStack::new(steak, 1).unwrap();
        let res = actor.run(&world, 0, |ctx| {
            item_behavior(steak).use_item(ctx, Hand::Main, stack)
        });
        assert!(res.consumes_action());
        assert!(matches!(
            actor.activity.eating,
            Some(EatingState {
                hand: Hand::Main,
                item,
                required_ticks: 32,
                ..
            }) if item == steak
        ));
        assert!(item_behavior(steak).on_finish_use(
            &actor.profile,
            &actor.health,
            &mut actor.hunger,
            stack
        ));
        assert_eq!(actor.hunger.food, 18);
        assert!((actor.hunger.saturation - 12.8).abs() < 0.01);

        // Slow natural regen at food >= 18 heals +1 HP after 80 ticks.
        let mut changed = false;
        let mut starved = false;
        for _ in 0..80 {
            let (c, s) = tick_hunger_and_regen(&mut actor.health, &mut actor.hunger);
            changed |= c;
            starved |= s;
        }
        assert!(changed && !starved);
        assert_eq!(actor.health.current, 15.0);

        // Starvation at food == 0 hurts down to 1.0 HP on Normal difficulty.
        actor.hunger.food = 0;
        actor.hunger.saturation = 0.0;
        actor.health.current = 2.0;
        let mut changed = false;
        let mut starved = false;
        for _ in 0..80 {
            let (c, s) = tick_hunger_and_regen(&mut actor.health, &mut actor.hunger);
            changed |= c;
            starved |= s;
        }
        assert!(changed && starved);
        assert_eq!(actor.health.current, 1.0);
    }

    #[test]
    fn block_behavior_dispatches_crafting_table_chest_furnace_doors_and_bed() {
        let world = World::new();
        let mut actor = TestActor::new(GameMode::Survival);
        let pos = BlockPos([2, 64, 2]);
        let table = crate::game::block_by_name("crafting_table")
            .unwrap()
            .default_state;
        world.set_block(pos, table);
        let res = actor.run(&world, 0, |ctx| {
            block_behavior(table).use_without_item(ctx, pos, table)
        });
        assert_eq!(res, InteractionResult::Success);
        assert!(matches!(
            actor.container.open.as_ref().map(|o| &o.kind),
            Some(ContainerKind::CraftingTable { .. })
        ));

        let furnace = crate::game::block_by_name("furnace").unwrap().default_state;
        world.set_block(pos, furnace);
        let res = actor.run(&world, 0, |ctx| {
            block_behavior(furnace).use_without_item(ctx, pos, furnace)
        });
        assert_eq!(res, InteractionResult::Success);
        assert!(matches!(
            actor.container.open.as_ref().map(|o| &o.kind),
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
        let res = actor.run(&world, 0, |ctx| {
            block_behavior(lower).use_without_item(ctx, pos, lower)
        });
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
        let res = actor.run(&world, 0, |ctx| {
            block_behavior(iron_door).use_without_item(ctx, pos, iron_door)
        });
        assert_eq!(res, InteractionResult::Pass);

        // Bed sets respawn point and directly advances world time to morning at night.
        let red_bed = crate::game::block_by_name("red_bed").unwrap().default_state;
        world.set_day_time(14_000);
        let res = actor.run(&world, 0, |ctx| {
            block_behavior(red_bed).use_without_item(ctx, pos, red_bed)
        });
        assert_eq!(res, InteractionResult::Success);
        assert_eq!(actor.profile.respawn_point, Some(pos));
        assert_eq!(world.time().day_time, DAY_LENGTH);

        // Gravity blocks report falls_with_gravity() == true.
        let sand = crate::game::block_by_name("sand").unwrap().default_state;
        assert!(block_behavior(sand).falls_with_gravity());
        assert!(!block_behavior(table).falls_with_gravity());
    }

    #[test]
    fn bucket_item_places_and_scoops_water_directly_in_world() {
        let world = World::new();
        let mut actor = TestActor::new(GameMode::Survival);
        // Stand at (8.5, 64.0, 8.5) looking straight down at grass block (8, 63, 8).
        actor.position = Position([8.5, 64.0, 8.5]);
        actor.rotation = Rotation {
            yaw: 0.0,
            pitch: 90.0,
        };

        let water_bucket = Item::by_name("water_bucket").unwrap();
        let bucket = Item::by_name("bucket").unwrap();
        let water_source = crate::game::block_by_name("water").unwrap().default_state;
        actor.inventory.set_slot(36, ItemStack::new(water_bucket, 1));

        // Water bucket mutates `world` directly, emits sound, and replaces hand with empty bucket.
        let place = actor.run(&world, 0, |ctx| {
            item_behavior(water_bucket).use_item(
                ctx,
                Hand::Main,
                ItemStack::new(water_bucket, 1).unwrap(),
            )
        });
        assert_eq!(place, InteractionResult::Success);
        assert_eq!(world.block_at(BlockPos([8, 64, 8])), water_source);
        assert_eq!(actor.inventory.hand(Hand::Main), ItemStack::new(bucket, 1));
        assert!(actor.out.0.iter().any(|e| matches!(
            e,
            GameOutput::PlaySound {
                sound_id: "minecraft:item.bucket.empty",
                ..
            }
        )));

        // Immediately scoop the water source back up — world already reflects the placed water!
        let scoop = actor.run(&world, 0, |ctx| {
            item_behavior(bucket).use_item(ctx, Hand::Main, ItemStack::new(bucket, 1).unwrap())
        });
        assert_eq!(scoop, InteractionResult::Success);
        assert_eq!(world.block_at(BlockPos([8, 64, 8])), crate::game::AIR_STATE);
        assert_eq!(
            actor.inventory.hand(Hand::Main),
            ItemStack::new(water_bucket, 1)
        );
        assert!(actor.out.0.iter().any(|e| matches!(
            e,
            GameOutput::PlaySound {
                sound_id: "minecraft:item.bucket.fill",
                ..
            }
        )));
    }
}
