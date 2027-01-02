#![allow(
    clippy::collapsible_if,
    clippy::manual_is_multiple_of,
    clippy::if_same_then_else
)]
//! Survival & creative block mining progress, tool durability, drops, and break events.

use crate::api::BlockBreakEvent;
use crate::core::{BlockPos, GameRegistries, Vec3};
use crate::entity::{EntityId, EntityIdentity, GameMode, MiningSession, PlayerState, Transform};
use crate::protocol::packets::{encode_block_changed_ack, encode_block_update, ids};
use crate::world::BlockEntity;
use crate::world::noise::coord_hash;
use rand::Rng;

use super::super::{OutboundPacket, ServerLevel};

fn ore_experience(name: &str) -> i32 {
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    match name.strip_prefix("deepslate_").unwrap_or(name) {
        "coal_ore" => rand::thread_rng().gen_range(0..=2),
        "nether_gold_ore" => rand::thread_rng().gen_range(0..=1),
        "lapis_ore" | "nether_quartz_ore" => rand::thread_rng().gen_range(2..=5),
        "redstone_ore" => rand::thread_rng().gen_range(1..=5),
        "diamond_ore" | "emerald_ore" => rand::thread_rng().gen_range(3..=7),
        _ => 0,
    }
}

impl ServerLevel {
    pub(in crate::server::level) async fn handle_break_block(
        &mut self,
        entity_id: EntityId,
        action: i32,
        pos: BlockPos,
        sequence: i32,
    ) {
        use crate::entity::mining::{calc_destroy_progress, session_progress};
        let dim = self.entity_dimension(entity_id).to_owned();
        if !self.can_act(entity_id) {
            self.cancel_player_actions(entity_id);
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    encode_block_changed_ack(sequence),
                ),
            );
            return;
        }
        let previous_block = self.get_world_block_in(&dim, pos).await;
        let (game_mode, on_ground, player_pos, tool, eye_height, haste, fatigue) = {
            let mut q = self
                .entities
                .query_one::<(&Transform, &PlayerState)>(entity_id);
            match q.get() {
                Ok((tf, player)) => (
                    player.game_mode,
                    tf.on_ground,
                    tf.position,
                    player.inventory.held_item().clone(),
                    player.eye_height(),
                    crate::entity::effect_amplifier(&player.effects, "minecraft:haste")
                        .unwrap_or(-1)
                        + 1,
                    crate::entity::effect_amplifier(&player.effects, "minecraft:mining_fatigue")
                        .unwrap_or(-1)
                        + 1,
                ),
                Err(_) => return,
            }
        };

        match action {
            crate::protocol::packets::ServerboundPlayerAction::START_DESTROY_BLOCK => {
                self.cancel_mining(entity_id);
                if previous_block == 0 {
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                }
                self.take_item_use(entity_id);
                if GameRegistries::global()
                    .block_name_from_state(previous_block)
                    .as_deref()
                    == Some("minecraft:dragon_egg")
                {
                    self.teleport_dragon_egg(&dim, pos, previous_block).await;
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                }
                if game_mode != GameMode::Survival {
                    self.break_block_now(entity_id, &dim, pos, previous_block, tool.clone(), false)
                        .await;
                } else {
                    let block_name = GameRegistries::global()
                        .block_name_from_state(previous_block)
                        .unwrap_or_default();
                    let underwater = self.is_underwater(&dim, player_pos, eye_height);
                    let has_aqua =
                        crate::entity::mining::enchantment_level(&tool, "minecraft:aqua_affinity")
                            .is_some_and(|l| l > 0);
                    let progress = calc_destroy_progress(
                        previous_block,
                        &block_name,
                        &tool,
                        on_ground,
                        underwater,
                        has_aqua,
                        haste.max(0) as u8,
                        fatigue.max(0) as u8,
                    );
                    if progress.delta_per_tick >= 1.0 {
                        self.break_block_now(
                            entity_id,
                            &dim,
                            pos,
                            previous_block,
                            tool.clone(),
                            true,
                        )
                        .await;
                    } else if progress.delta_per_tick <= 0.0 {
                        self.send_to(
                            entity_id,
                            OutboundPacket::new(
                                ids::PLAY_CB_BLOCK_UPDATE,
                                encode_block_update(pos, previous_block as i32),
                            ),
                        );
                    } else {
                        let stage = crate::entity::mining::crack_stage(progress.delta_per_tick);
                        self.begin_mining(
                            entity_id,
                            MiningSession {
                                pos,
                                start_tick: self.current_tick,
                                delta: progress.delta_per_tick,
                                accumulated: progress.delta_per_tick,
                                delayed_destroy: false,
                                delayed_start_tick: 0,
                                last_stage: stage,
                                block_state: previous_block,
                            },
                        );
                    }
                }
            }
            crate::protocol::packets::ServerboundPlayerAction::CHANGE_DESTROY_DIRECTION => {
                // Keep active mining session alive while acknowledging the sequence below.
            }
            crate::protocol::packets::ServerboundPlayerAction::ABORT_DESTROY_BLOCK => {
                // ABORT_DESTROY_BLOCK
                if self.mining_session(entity_id).is_some_and(|m| m.pos == pos) {
                    self.cancel_mining(entity_id);
                }
            }
            crate::protocol::packets::ServerboundPlayerAction::STOP_DESTROY_BLOCK => {
                // STOP_DESTROY_BLOCK
                let session = self.mining_session(entity_id).filter(|m| m.pos == pos);
                let Some(session) = session.as_ref().filter(|m| m.block_state == previous_block)
                else {
                    if session.is_some() {
                        self.cancel_mining(entity_id);
                    }
                    // Resync authoritative block state so client doesn't desync on missing session.
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_UPDATE,
                            encode_block_update(pos, previous_block as i32),
                        ),
                    );
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_CHANGED_ACK,
                            encode_block_changed_ack(sequence),
                        ),
                    );
                    return;
                };

                let cur_delta = self.calc_player_block_delta(&dim, entity_id, previous_block);
                let progress = session_progress(session, self.current_tick);
                if progress >= 0.7 || cur_delta >= 1.0 {
                    self.cancel_mining(entity_id);
                    self.break_block_now(entity_id, &dim, pos, previous_block, tool.clone(), true)
                        .await;
                } else if cur_delta > 0.0 {
                    // Vanilla `hasDelayedDestroy`: keep the session alive so `tick_player_mining`
                    // completes the break as soon as accumulated progress reaches 1.0.
                    if let Some(session) =
                        self.entities.query_one_mut::<&mut MiningSession>(entity_id)
                    {
                        // Repeated STOP packets must not extend the original deadline.
                        if !session.delayed_destroy {
                            session.delayed_destroy = true;
                            session.delayed_start_tick = self.current_tick;
                        }
                        session.delta = cur_delta;
                    }
                } else {
                    self.cancel_mining(entity_id);
                    self.send_to(
                        entity_id,
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_UPDATE,
                            encode_block_update(pos, previous_block as i32),
                        ),
                    );
                }
            }
            _ => {}
        }

        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_CHANGED_ACK,
                encode_block_changed_ack(sequence),
            ),
        );
    }

    fn is_underwater(&self, dim: &str, pos: Vec3, eye_height: f64) -> bool {
        let eye_y = pos.y + eye_height;
        let eye = Vec3::new(pos.x, eye_y, pos.z).block_pos();
        crate::entity::physics::eyes_in_water(
            eye_y,
            eye,
            self.get_world_block_sync(dim, eye),
            || self.get_world_block_sync(dim, eye.offset(0, 1, 0)),
        )
    }

    fn calc_player_block_delta(&self, dim: &str, entity_id: EntityId, block_state: u32) -> f32 {
        use crate::entity::mining::{calc_destroy_progress, enchantment_level};
        let mut q = self
            .entities
            .query_one::<(&Transform, &PlayerState)>(entity_id);
        let Ok((tf, player)) = q.get() else {
            return 0.0;
        };
        let block_name = GameRegistries::global()
            .block_name_from_state(block_state)
            .unwrap_or_default();
        let tool = player.inventory.held_item();
        let underwater = self.is_underwater(dim, tf.position, player.eye_height());
        let has_aqua = enchantment_level(tool, "minecraft:aqua_affinity").is_some_and(|l| l > 0);
        let haste =
            (crate::entity::effect_amplifier(&player.effects, "minecraft:haste").unwrap_or(-1) + 1)
                .max(0) as u8;
        let fatigue = (crate::entity::effect_amplifier(&player.effects, "minecraft:mining_fatigue")
            .unwrap_or(-1)
            + 1)
        .max(0) as u8;
        calc_destroy_progress(
            block_state,
            &block_name,
            tool,
            tf.on_ground,
            underwater,
            has_aqua,
            haste,
            fatigue,
        )
        .delta_per_tick
    }

    pub(in crate::server::level) fn broadcast_destruction(
        &self,
        dim: &str,
        pos: BlockPos,
        breaker_id: EntityId,
        stage: u8,
    ) {
        self.broadcast_chunk_in_dimension(
            dim,
            pos.chunk_pos(),
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_DESTRUCTION,
                crate::protocol::packets::encode_block_destruction(breaker_id, pos, stage),
            ),
        );
    }

    pub(in crate::server::level) async fn tick_player_mining(&mut self) {
        use crate::server::level::systems::mining::{MiningStep, advance};
        let active: Vec<_> = self
            .entities
            .query::<(&EntityIdentity, &MiningSession)>()
            .iter()
            .map(|(ident, s)| (ident.id, ident.dimension.clone(), s.pos, s.block_state))
            .collect();

        let mut updates: Vec<(String, BlockPos, EntityId, u8)> = Vec::new();
        self.profile
            .count(crate::server::level::TickPhase::Mining, active.len());

        let mut to_break = Vec::new();
        let mut to_rollback: Vec<(EntityId, BlockPos, u32)> = Vec::new();

        for (eid, dim, pos, expected_state) in active {
            let current_state = self.get_world_block_sync(&dim, pos);
            if current_state == 0 || current_state != expected_state || !self.can_act(eid) {
                self.take_mining(eid);
                to_rollback.push((eid, pos, current_state));
                updates.push((dim, pos, eid, 255));
                continue;
            }

            let delta = self.calc_player_block_delta(&dim, eid, current_state);
            let Some(session) = self.entities.query_one_mut::<&mut MiningSession>(eid) else {
                continue;
            };
            match advance(session, self.current_tick, delta) {
                MiningStep::Continue => (),
                MiningStep::Crack(stage) => updates.push((dim, pos, eid, stage)),
                MiningStep::Complete => {
                    self.take_mining(eid);
                    updates.push((dim.clone(), pos, eid, 255));
                    to_break.push((eid, dim, pos, current_state));
                }
                MiningStep::Timeout => {
                    self.take_mining(eid);
                    updates.push((dim, pos, eid, 255));
                    to_rollback.push((eid, pos, current_state));
                }
            }
        }

        for (dim, pos, breaker, stage) in updates {
            self.broadcast_destruction(&dim, pos, breaker, stage);
        }
        for (eid, pos, state) in to_rollback {
            self.send_to(
                eid,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_UPDATE,
                    encode_block_update(pos, state as i32),
                ),
            );
        }
        // Archetype iteration order must not decide simultaneous claims on one block.
        to_break.sort_unstable_by_key(|entry| entry.0);
        for (eid, dim, pos, prev_block) in to_break {
            if self.entity_dimension(eid) != dim {
                continue;
            }
            let state = self.get_world_block_sync(&dim, pos);
            if state != prev_block {
                self.send_to(
                    eid,
                    OutboundPacket::new(
                        ids::PLAY_CB_BLOCK_UPDATE,
                        encode_block_update(pos, state as i32),
                    ),
                );
                continue;
            }
            let Some(tool) = self.with_player(eid, |p| p.inventory.held_item().clone()) else {
                continue;
            };
            self.break_block_now(eid, &dim, pos, prev_block, tool, true)
                .await;
        }
    }

    async fn break_block_now(
        &mut self,
        entity_id: EntityId,
        dim: &str,
        pos: BlockPos,
        previous_block: u32,
        tool: crate::entity::ItemStack,
        survival: bool,
    ) {
        let mut ev = BlockBreakEvent {
            entity_id,
            pos,
            previous_block,
            cancelled: false,
        };
        self.events.dispatch(&mut ev);
        if ev.cancelled {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_UPDATE,
                    encode_block_update(pos, previous_block as i32),
                ),
            );
            return;
        }
        let previous_name = GameRegistries::global().block_name_from_state(previous_block);
        let removed_be = if previous_name.as_deref().is_some_and(|n| {
            n.ends_with("sign")
                || n.contains("chest")
                || n.contains("furnace")
                || n == "minecraft:smoker"
                || n == "minecraft:hopper"
        }) {
            let chunks = self.chunks_for_dimension(dim);
            if let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await {
                let chunk = handle.read().expect("chunk lock poisoned");
                chunk.block_entity(pos).cloned()
            } else {
                None
            }
        } else {
            None
        };
        if let Some(name) = previous_name.as_deref()
            && crate::core::TagRegistry::global()
                .has_block_tag("minecraft:guarded_by_piglins", name)
        {
            self.anger_nearby_piglins(entity_id, false);
        }
        if let Some(name) = previous_name.as_deref()
            && (name.ends_with("sign")
                || name.contains("chest")
                || name.contains("furnace")
                || name == "minecraft:smoker"
                || name == "minecraft:crafting_table"
                || name == "minecraft:enchanting_table")
        {
            self.close_block_viewers(dim, pos).await;
        }
        let mut chest_partner_reset = None;
        if let Some(name) = previous_name.as_deref()
            && matches!(name, "minecraft:chest" | "minecraft:trapped_chest")
        {
            let (primary, partner) = self.resolve_chest_halves(dim, pos, name).await;
            let other = if primary == pos {
                partner
            } else {
                Some(primary)
            };
            if let Some(other_pos) = other {
                self.close_block_viewers(dim, other_pos).await;
                let other_state = self.get_world_block_in(dim, other_pos).await;
                let table = crate::core::BlockStateTable::global();
                let facing = table
                    .properties(other_state)
                    .into_iter()
                    .find(|(k, _)| k == "facing")
                    .map(|(_, v)| v)
                    .unwrap_or_else(|| "north".to_owned());
                if let Some(single_state) = table.state_id(
                    name,
                    &[
                        ("type".to_owned(), "single".to_owned()),
                        ("facing".to_owned(), facing),
                    ],
                ) {
                    chest_partner_reset = Some((other_pos, single_state));
                }
            }
        }
        let mut companion_break = None;
        if let Some(name) = previous_name.as_deref() {
            if name.ends_with("_door") {
                let state = self.get_world_block_in(dim, pos).await;
                let props = crate::core::BlockStateTable::global().properties(state);
                let half = props
                    .iter()
                    .find(|(k, _)| k == "half")
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("lower");
                companion_break = Some(if half == "lower" {
                    pos.offset(0, 1, 0)
                } else {
                    pos.offset(0, -1, 0)
                });
            } else if name.ends_with("_bed") {
                let state = self.get_world_block_in(dim, pos).await;
                let props = crate::core::BlockStateTable::global().properties(state);
                let part = props
                    .iter()
                    .find(|(k, _)| k == "part")
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("foot");
                let facing = props
                    .iter()
                    .find(|(k, _)| k == "facing")
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("north");
                let (dx, dz) = match facing {
                    "north" => (0, -1),
                    "south" => (0, 1),
                    "west" => (-1, 0),
                    _ => (1, 0),
                };
                let (dx, dz) = if part == "foot" { (dx, dz) } else { (-dx, -dz) };
                companion_break = Some(pos.offset(dx, 0, dz));
            }
        }
        // Level.removeBlock keeps the broken block's fluid state as the legacy liquid block.
        let post_break = crate::entity::physics::fluid_cell(previous_block).map(|cell| {
            let name = match cell.kind {
                crate::entity::physics::Liquid::Water => "minecraft:water",
                crate::entity::physics::Liquid::Lava => "minecraft:lava",
            };
            crate::core::BlockStateTable::global()
                .state_id_from_str_pairs(name, &[("level", &cell.level.min(15).to_string())])
                .unwrap_or(0)
        });
        self.set_world_block_in(dim, pos, post_break.unwrap_or(0))
            .await;
        if let Some((other_pos, single_state)) = chest_partner_reset {
            self.set_world_block_in(dim, other_pos, single_state).await;
        }
        if let Some(cpos) = companion_break
            && let Some(cname) = GameRegistries::global()
                .block_name_from_state(self.get_world_block_in(dim, cpos).await)
            && (cname.ends_with("_door") || cname.ends_with("_bed"))
        {
            self.set_world_block_in(dim, cpos, 0).await;
        }
        let drop_pos = Vec3::new(
            f64::from(pos.x) + 0.5,
            f64::from(pos.y) + 0.5,
            f64::from(pos.z) + 0.5,
        );
        let is_shulker = previous_name
            .as_deref()
            .is_some_and(|n| n.ends_with("shulker_box"));
        let mut shulker_items_nbt: Option<crate::nbt::NbtCompound> = None;
        if let Some(be) = removed_be {
            if is_shulker && let BlockEntity::Chest { items } = be {
                if !items.is_empty() {
                    let mut list = Vec::new();
                    for (slot, stack) in items {
                        if !stack.is_empty() {
                            let mut entry = stack.to_nbt();
                            entry.insert("Slot", crate::nbt::NbtTag::Byte(slot as i8));
                            list.push(crate::nbt::NbtTag::Compound(entry));
                        }
                    }
                    if !list.is_empty() {
                        let mut c = crate::nbt::NbtCompound::new();
                        c.insert("zcraft_container", crate::nbt::NbtTag::List(list));
                        shulker_items_nbt = Some(c);
                    }
                }
            } else {
                for stack in be.into_item_contents() {
                    if !stack.is_empty() {
                        self.spawn_block_drop(dim, stack, drop_pos);
                    }
                }
            }
        }
        // Breaking logs detaches nearby non-persistent leaves so random ticks decay them.
        if previous_name
            .as_deref()
            .is_some_and(|n| n.ends_with("_log") || n.ends_with("_wood") || n.ends_with("_stem"))
        {
            self.mark_detached_leaves(dim, pos).await;
        }
        if previous_name
            .as_deref()
            .is_some_and(|n| n.contains("furnace") || n == "minecraft:smoker")
        {
            self.unmark_furnace_active(dim, pos);
        }
        // The mining client has already played the break event locally.
        self.broadcast_within_range_in_dimension(
            dim,
            drop_pos,
            entity_id,
            64.0 * 64.0,
            OutboundPacket::new(
                ids::PLAY_CB_LEVEL_EVENT,
                crate::protocol::packets::encode_level_event(
                    2001,
                    pos,
                    previous_block as i32,
                    false,
                ),
            ),
        );

        if survival && previous_block != 0 {
            if let Some(living) = self.entities.living_mut(entity_id) {
                crate::entity::hunger::add_exhaustion(
                    living,
                    crate::entity::hunger::EXHAUSTION_MINE,
                );
            }
            if let Some(block_name) = GameRegistries::global().block_name_from_state(previous_block)
            {
                let seed = coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z);
                if is_shulker {
                    if let Some(mut stack) = crate::entity::ItemStack::from_name(&block_name, 1) {
                        if let Some(nbt) = shulker_items_nbt {
                            stack.components_mut().custom_data = Some(nbt);
                        }
                        self.spawn_block_drop(dim, stack, drop_pos);
                    }
                } else {
                    let has_silk =
                        crate::entity::mining::enchantment_level(&tool, "minecraft:silk_touch")
                            .is_some_and(|l| l > 0);
                    if crate::server::level::mob_ai::is_infested_block_name(&block_name)
                        && !has_silk
                    {
                        if let Some(sf) = self.spawn_mob_in(
                            dim,
                            crate::entity::ai::SILVERFISH,
                            Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5),
                        ) {
                            self.broadcast_to_observers(
                                dim,
                                sf,
                                false,
                                OutboundPacket::new(
                                    ids::PLAY_CB_ENTITY_EVENT,
                                    crate::protocol::packets::encode_entity_event(sf, 60),
                                ),
                            );
                        }
                    }
                    let can_harvest = crate::entity::mining::can_harvest_block(
                        previous_block,
                        &block_name,
                        &tool,
                    );
                    if can_harvest {
                        let drops = self.gameplay_data.loot_tables.roll_block_drop_with_tool(
                            &block_name,
                            &tool,
                            seed,
                        );
                        for stack in drops {
                            self.spawn_block_drop(dim, stack, drop_pos);
                        }
                        if !has_silk {
                            let xp = ore_experience(&block_name);
                            if xp > 0 {
                                self.spawn_experience_orbs(dim, drop_pos, xp);
                            }
                        }
                    }
                }
            }
            self.damage_held_tool(entity_id, &tool, pos, previous_block);
        }
    }

    async fn mark_detached_leaves(&mut self, dim: &str, broken_log: BlockPos) {
        let regs = GameRegistries::global();
        let table = crate::core::BlockStateTable::global();
        let mut to_update: Vec<(BlockPos, u32)> = Vec::new();
        for dx in -4..=4 {
            for dy in -4..=4 {
                for dz in -4..=4 {
                    let p = broken_log.offset(dx, dy, dz);
                    let st = self.get_world_block_sync(dim, p);
                    let Some(name) = regs.block_name_from_state(st) else {
                        continue;
                    };
                    if !name.ends_with("_leaves") {
                        continue;
                    }
                    let mut props = table.properties(st);
                    if props.iter().any(|(k, v)| k == "persistent" && v == "true") {
                        continue;
                    }
                    // Check if any log remains within 4 blocks of this leaf.
                    let mut has_log = false;
                    'log_scan: for lx in -4..=4 {
                        for ly in -4..=4 {
                            for lz in -4..=4 {
                                let lst = self.get_world_block_sync(dim, p.offset(lx, ly, lz));
                                if regs.block_name_from_state(lst).is_some_and(|n| {
                                    n.ends_with("_log")
                                        || n.ends_with("_wood")
                                        || n.ends_with("_stem")
                                }) {
                                    has_log = true;
                                    break 'log_scan;
                                }
                            }
                        }
                    }
                    if !has_log {
                        super::interactions::set_prop(&mut props, "distance", "7".to_owned());
                        if let Some(new_st) = table.state_id(&name, &props) {
                            to_update.push((p, new_st));
                        }
                    }
                }
            }
        }
        for (p, st) in to_update {
            self.set_world_block_in(dim, p, st).await;
        }
    }

    pub(super) fn damage_held_tool(
        &mut self,
        entity_id: EntityId,
        tool: &crate::entity::ItemStack,
        pos: BlockPos,
        broken_block_state: u32,
    ) {
        if tool.is_empty() {
            return;
        }
        let tables = crate::core::GameplayTables::global();
        // Zero-hardness blocks (grass, torches, flowers, redstone) never consume tool durability,
        // and non-tool items (bows, shields, armor) have `item_damage_per_block == 0`.
        if tables.block_destroy_speed(broken_block_state) <= 0.0 {
            return;
        }
        let max_damage = tool
            .components()
            .max_damage
            .map(|d| d.max(0) as u32)
            .unwrap_or_else(|| u32::from(tables.item_max_damage(tool.item_id)));
        if max_damage == 0 || tool.components().unbreakable {
            return;
        }
        let amount = u32::from(tables.item_damage_per_block(tool.item_id));
        if amount == 0 {
            return;
        }
        if let Some(unbreaking) =
            crate::entity::mining::enchantment_level(tool, "minecraft:unbreaking")
            && unbreaking > 0
        {
            let roll = coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z);
            if roll % (u64::from(unbreaking) + 1) != 0 {
                return;
            }
        }
        let old_damage = tool.components().damage.unwrap_or(0).max(0) as u32;
        let new_damage = old_damage.saturating_add(amount);
        let (slot_idx, broken, mut updated) = {
            let Some(player) = self.entities.player_mut(entity_id) else {
                return;
            };
            let idx = player.inventory.selected_slot_index();
            let mut stack = player.inventory.get(idx).clone();
            if stack.is_empty() {
                return;
            }
            let broken = new_damage >= max_damage;
            if broken {
                stack = crate::entity::ItemStack::empty();
            } else {
                stack.components_mut().damage = Some(new_damage as i32);
            }
            player.inventory.set(idx, stack.clone());
            (idx, broken, stack)
        };
        let state_id = self
            .entities
            .player_mut(entity_id)
            .map(|p| p.inventory.next_state_id())
            .unwrap_or(1);
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_CONTAINER_SET_SLOT,
                crate::protocol::packets::encode_container_set_slot(
                    0,
                    state_id,
                    slot_idx as i16,
                    &updated,
                ),
            ),
        );
        let _ = &mut updated;
        if broken {
            if let Some(sound_id) = tables.sound_event_id("minecraft:entity.item.break") {
                self.send_to(
                    entity_id,
                    OutboundPacket::new(
                        ids::PLAY_CB_SOUND,
                        crate::protocol::packets::encode_sound(
                            sound_id,
                            0,
                            Vec3::new(
                                f64::from(pos.x) + 0.5,
                                f64::from(pos.y) + 0.5,
                                f64::from(pos.z) + 0.5,
                            ),
                            1.0,
                            1.0,
                            0,
                        ),
                    ),
                );
            }
        }
        self.broadcast_player_equipment(entity_id);
    }
}
