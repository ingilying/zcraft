//! Player metadata, pose, equipment and ability synchronization (Phase 5 Steps 3-4).

use crate::entity::{EntityId, GameMode, ItemStack, OFFHAND_SLOT};
use crate::protocol::entity_data::{
    DATA_MAIN_HAND, DATA_POSE, DATA_SHARED_FLAGS, DATA_SKIN_PARTS, EntityDataValue,
    encode_set_entity_data, encode_set_equipment, player_pose,
};
use crate::protocol::packets::{encode_swing_animation, ids};

use super::{ENTITY_TRACKING_RANGE_SQ, OutboundPacket, ServerLevel};

impl ServerLevel {
    /// Sends any non-default persisted player state (game mode, abilities, position, health, XP,
    /// active effects) after initial join packets when restored from `playerdata/<uuid>.dat`.
    pub(super) fn sync_restored_player_state(&mut self, entity_id: EntityId) {
        let Some(entity) = self.entities.get(&entity_id) else {
            return;
        };
        let Some(player) = entity.player.as_ref() else {
            return;
        };
        let mode = player.game_mode;
        let living = entity.living;
        let xp = (player.xp_progress, player.xp_level, player.total_xp);
        let effects = player.effects.clone();

        if mode != GameMode::Creative {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_GAME_EVENT,
                    crate::protocol::packets::encode_game_event(3, mode.as_f32()),
                ),
            );
            let flags = crate::server::command::abilities_flags(mode);
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_PLAYER_ABILITIES,
                    crate::protocol::packets::encode_player_abilities(flags, 0.05, 0.1),
                ),
            );
        }
        if let Some(l) = living
            && (l.health != 20.0 || l.food != 20 || (l.saturation - 5.0).abs() > 1e-4)
        {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_HEALTH,
                    crate::protocol::packets::encode_set_health(l.health, l.food, l.saturation),
                ),
            );
        }
        if xp.1 > 0 || xp.2 > 0 || xp.0 > 0.0 {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_EXPERIENCE,
                    crate::protocol::packets::encode_set_experience(xp.0, xp.1, xp.2),
                ),
            );
        }
        for effect in effects {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_UPDATE_MOB_EFFECT,
                    crate::protocol::packets::encode_update_mob_effect(
                        entity_id,
                        effect.effect_id,
                        effect.amplifier,
                        effect.duration,
                        effect.flags,
                    ),
                ),
            );
        }
    }

    pub(super) fn player_equipment(&self, entity_id: EntityId) -> Vec<(u8, ItemStack)> {
        let Some(player) = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
        else {
            return Vec::new();
        };
        let inv = &player.inventory;
        vec![
            (0, inv.held_item().clone()),
            (1, inv.get(OFFHAND_SLOT).clone()),
            (2, inv.get(8).clone()), // feet
            (3, inv.get(7).clone()), // legs
            (4, inv.get(6).clone()), // chest
            (5, inv.get(5).clone()), // head
        ]
    }

    pub(super) fn broadcast_player_equipment(&mut self, entity_id: EntityId) {
        let Some((dim, pos)) = self
            .entities
            .get(&entity_id)
            .map(|e| (e.dimension.clone(), e.transform.position))
        else {
            return;
        };
        let slots = self.player_equipment(entity_id);
        if slots.is_empty() {
            return;
        }
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_SET_EQUIPMENT,
            encode_set_equipment(entity_id, &slots),
        );
        self.broadcast_within_range_in_dimension(
            &dim,
            pos,
            entity_id,
            ENTITY_TRACKING_RANGE_SQ,
            pkt,
        );
    }

    pub(super) fn broadcast_player_equipment_to_others(&mut self, entity_id: EntityId) {
        self.broadcast_player_equipment(entity_id);
    }

    fn broadcast_player_metadata(
        &mut self,
        entity_id: EntityId,
        entries: &[(u8, EntityDataValue)],
    ) {
        let Some((dim, pos)) = self
            .entities
            .get(&entity_id)
            .map(|e| (e.dimension.clone(), e.transform.position))
        else {
            return;
        };
        let Ok(body) = encode_set_entity_data(entity_id, entries) else {
            return;
        };
        let pkt = OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body);
        self.broadcast_within_range_in_dimension(
            &dim,
            pos,
            entity_id,
            ENTITY_TRACKING_RANGE_SQ,
            pkt,
        );
    }

    fn player_pose_entries(&self, entity_id: EntityId) -> Option<Vec<(u8, EntityDataValue)>> {
        let entity = self.entities.get(&entity_id)?;
        let player = entity.player.as_ref()?;
        let on_fire = entity.living.is_some_and(|l| l.fire_ticks > 0);
        let pose = if player.sleeping_pos.is_some() {
            crate::protocol::entity_data::POSE_SLEEPING
        } else if player.fall_flying {
            crate::protocol::entity_data::POSE_FALL_FLYING
        } else {
            player_pose(player.sneaking)
        };
        Some(vec![
            (
                DATA_SHARED_FLAGS,
                EntityDataValue::Byte(crate::protocol::entity_data::shared_flags_full(
                    on_fire,
                    player.sneaking,
                    player.sprinting,
                    false,
                    player.fall_flying,
                )),
            ),
            (DATA_POSE, EntityDataValue::Pose(pose)),
        ])
    }

    pub(super) fn handle_client_info(
        &mut self,
        entity_id: EntityId,
        skin_parts: u8,
        main_hand: u8,
        view_distance: Option<i32>,
    ) {
        let view_update = {
            let Some(entity) = self.entities.get_mut(&entity_id) else {
                return;
            };
            let Some(player) = entity.player.as_mut() else {
                return;
            };
            player.skin_parts = skin_parts;
            player.main_hand = main_hand;
            let dim = entity.dimension.clone();
            let cur_chunk = player.current_chunk;
            view_distance.and_then(|new_vd| {
                let clamped = new_vd.clamp(0, 16);
                if clamped != player.view_distance {
                    let old_vd = player.view_distance;
                    player.view_distance = clamped;
                    Some((dim, cur_chunk, old_vd, clamped))
                } else {
                    None
                }
            })
        };
        self.broadcast_player_metadata(
            entity_id,
            &[
                (DATA_SKIN_PARTS, EntityDataValue::Byte(skin_parts)),
                (DATA_MAIN_HAND, EntityDataValue::HumanoidArm(main_hand)),
            ],
        );
        self.broadcast_player_equipment_to_others(entity_id);

        if let Some((dim_id, center, _old_vd, new_vd)) = view_update
            && let Some(dim) = self.dimensions.get_mut(&dim_id)
        {
            dim.runtime
                .chunk_loader
                .update_player(entity_id, center, new_vd, &self.net);
        }
    }

    pub(super) fn handle_player_input(&mut self, entity_id: EntityId, flags: u8) {
        let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        else {
            return;
        };
        let sneaking = flags & 0x20 != 0;
        let sprinting = flags & 0x40 != 0;
        if sneaking && player.riding_vehicle_id.is_some() {
            self.dismount_vehicle(entity_id);
        }
        let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        else {
            return;
        };
        if player.sneaking == sneaking && player.sprinting == sprinting {
            return;
        }
        player.sneaking = sneaking;
        player.sprinting = sprinting;
        if let Some(entries) = self.player_pose_entries(entity_id) {
            self.broadcast_player_metadata(entity_id, &entries);
        }
    }

    pub(super) fn handle_player_command_state(
        &mut self,
        entity_id: EntityId,
        action: i32,
        data: i32,
    ) {
        let mut wake_up = false;
        {
            let Some(entity) = self.entities.get_mut(&entity_id) else {
                return;
            };
            let on_ground = entity.transform.on_ground;
            let Some(player) = entity.player.as_mut() else {
                return;
            };
            match action {
                0 => {
                    // STOP_SLEEPING
                    if player.sleeping_pos.take().is_some() {
                        player.sleep_ticks = 0;
                        wake_up = true;
                    }
                }
                1 => player.sprinting = true,
                2 => player.sprinting = false,
                6 => {
                    // START_FALL_FLYING: validate elytra in chest slot (6) with durability > 1.
                    let _ = data;
                    if !on_ground && !player.flying {
                        let chest = player.inventory.get(6);
                        let is_elytra = !chest.is_empty()
                            && crate::core::GameRegistries::global()
                                .items
                                .get_key_by_id(chest.item_id)
                                .is_some_and(|k| k.to_string() == "minecraft:elytra");
                        if is_elytra {
                            let max_dmg = chest
                                .components
                                .max_damage
                                .or_else(|| chest.max_damage())
                                .unwrap_or(432);
                            let cur_dmg = chest.components.damage.unwrap_or(0);
                            if cur_dmg < max_dmg - 1 {
                                player.fall_flying = true;
                                player.fall_flying_ticks = 0;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if wake_up {
            let dim = self.entity_dimension(entity_id).to_owned();
            if let Ok(body) = encode_set_entity_data(
                entity_id,
                &[(
                    crate::protocol::entity_data::DATA_SLEEPING_POS,
                    EntityDataValue::OptionalBlockPos(None),
                )],
            ) {
                self.broadcast_in_dimension(
                    &dim,
                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                );
            }
        }
        if let Some(entries) = self.player_pose_entries(entity_id) {
            self.broadcast_player_metadata(entity_id, &entries);
        }
    }

    pub(super) fn handle_player_punch(&mut self, entity_id: EntityId) {
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            player.ticks_since_last_attack = 0;
        }
        let Some((dim, pos)) = self
            .entities
            .get(&entity_id)
            .map(|e| (e.dimension.clone(), e.transform.position))
        else {
            return;
        };
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_SWING_ANIMATION,
            encode_swing_animation(entity_id, 0, 1, 6),
        );
        self.broadcast_within_range_in_dimension(
            &dim,
            pos,
            entity_id,
            ENTITY_TRACKING_RANGE_SQ,
            pkt,
        );
    }

    pub(super) fn handle_player_abilities(&mut self, entity_id: EntityId, flags: u8) {
        let Some(entity) = self.entities.get_mut(&entity_id) else {
            return;
        };
        let Some(player) = entity.player.as_mut() else {
            return;
        };
        let can_fly = matches!(player.game_mode, GameMode::Creative | GameMode::Spectator);
        if can_fly {
            player.flying = flags & 0x02 != 0;
        } else {
            player.flying = false;
        }
        if player.flying
            && let Some(living) = entity.living.as_mut()
        {
            living.fall_distance = 0.0;
        }
    }
}

impl ServerLevel {
    pub(super) async fn handle_use_item(
        &mut self,
        entity_id: EntityId,
        hand: i32,
        sequence: i32,
        y_rot: f32,
        x_rot: f32,
    ) {
        let Some((slot, stack, dim, pos, sneaking, is_survival, yaw, pitch)) =
            self.entities.get(&entity_id).and_then(|entity| {
                let player = entity.player.as_ref()?;
                let slot = if hand == 1 {
                    OFFHAND_SLOT
                } else {
                    player.inventory.selected_slot_index()
                };
                let stack = player.inventory.get(slot).clone();
                Some((
                    slot,
                    stack,
                    entity.dimension.clone(),
                    entity.transform.position,
                    player.sneaking,
                    player.game_mode == GameMode::Survival,
                    if y_rot.is_finite() {
                        y_rot
                    } else {
                        entity.transform.yaw
                    },
                    if x_rot.is_finite() {
                        x_rot
                    } else {
                        entity.transform.pitch
                    },
                ))
            })
        else {
            return;
        };
        if stack.is_empty() {
            return;
        }
        let name = crate::core::GameRegistries::global()
            .items
            .get_key_by_id(stack.item_id)
            .map(ToString::to_string)
            .unwrap_or_default();

        if name == "minecraft:ender_eye" {
            let can_use = matches!(hand, 0 | 1)
                && self.entities.get(&entity_id).is_some_and(|entity| {
                    entity.living.as_ref().is_some_and(|living| !living.dead)
                        && entity
                            .player
                            .as_ref()
                            .is_some_and(|player| player.game_mode != GameMode::Spectator)
                });
            if can_use && dim == crate::world::DIM_OVERWORLD {
                let reach = if is_survival { 4.5 } else { 5.0 };
                let direction = crate::entity::launch_velocity(yaw, pitch, 1.0);
                let eye_y = pos.y + if sneaking { 1.27 } else { 1.62 };
                let eye = crate::core::Vec3::new(pos.x, eye_y, pos.z);
                let end = crate::core::Vec3::new(
                    eye.x + direction.x * reach,
                    eye.y + direction.y * reach,
                    eye.z + direction.z * reach,
                );
                let min =
                    crate::core::Vec3::new(eye.x.min(end.x), eye.y.min(end.y), eye.z.min(end.z))
                        .block_pos();
                let max =
                    crate::core::Vec3::new(eye.x.max(end.x), eye.y.max(end.y), eye.z.max(end.z))
                        .block_pos();
                let mut hit = None;
                let mut closest = f64::INFINITY;
                for x in min.x..=max.x {
                    for y in min.y..=max.y {
                        for z in min.z..=max.z {
                            let block = crate::core::BlockPos::new(x, y, z);
                            let state = self.get_world_block_sync(&dim, block);
                            if let Some(name) =
                                crate::core::GameRegistries::global().block_name_from_state(state)
                                && let Some(shape) = crate::world::placement::block_collision_aabb(
                                    &name, state, block,
                                )
                                && let Some(t) =
                                    crate::entity::segment_aabb_intersect(eye, end, shape, 0.0)
                                && t < closest
                            {
                                closest = t;
                                hit = Some(name);
                            }
                        }
                    }
                }
                if hit.as_deref() != Some(crate::world::end_portal::FRAME)
                    && let Some(target) = self
                        .chunks_for_dimension(&dim)
                        .generator()
                        .nearest_stronghold(pos.block_pos())
                {
                    let mut remaining = stack;
                    let item = remaining.split(1);
                    let origin = crate::core::Vec3::new(pos.x, pos.y + 0.9, pos.z);
                    self.launch_ender_eye(
                        entity_id,
                        origin,
                        target,
                        item,
                        rand::random::<u32>() % 5,
                    );
                    if is_survival
                        && let Some(player) = self
                            .entities
                            .get_mut(&entity_id)
                            .and_then(|entity| entity.player.as_mut())
                    {
                        player.inventory.set(slot, remaining);
                        self.sync_inventory(entity_id);
                        self.broadcast_player_equipment(entity_id);
                    }
                }
            }
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    crate::protocol::packets::encode_block_changed_ack(sequence),
                ),
            );
            return;
        }

        // Vanilla fluid raycast for empty bucket scooping and water/lava bucket placement via UseItem.
        if matches!(
            name.as_str(),
            "minecraft:bucket" | "minecraft:water_bucket" | "minecraft:lava_bucket"
        ) {
            let eye_y = pos.y + if sneaking { 1.27 } else { 1.62 };
            let yaw_rad = f64::from(yaw).to_radians();
            let pitch_rad = f64::from(pitch).to_radians();
            let dir_x = -yaw_rad.sin() * pitch_rad.cos();
            let dir_y = -pitch_rad.sin();
            let dir_z = yaw_rad.cos() * pitch_rad.cos();

            let regs = crate::core::GameRegistries::global();
            let table = crate::core::BlockStateTable::global();
            let light_table = crate::world::BlockLightTable::global();

            let mut prev_bp: Option<crate::core::BlockPos> = None;
            let mut last_checked: Option<crate::core::BlockPos> = None;
            for step in 1..=50 {
                let dist = f64::from(step) * 0.1;
                let bp = crate::core::BlockPos::new(
                    (pos.x + dir_x * dist).floor() as i32,
                    (eye_y + dir_y * dist).floor() as i32,
                    (pos.z + dir_z * dist).floor() as i32,
                );
                if last_checked == Some(bp) {
                    continue;
                }
                last_checked = Some(bp);
                let state = self.get_world_block_in(&dim, bp).await;
                let bname = regs.block_name_from_state(state);

                if name == "minecraft:bucket" {
                    if matches!(bname.as_deref(), Some("minecraft:water" | "minecraft:lava")) {
                        let level = table
                            .properties(state)
                            .iter()
                            .find(|(k, _)| k == "level")
                            .and_then(|(_, v)| v.parse::<u32>().ok())
                            .unwrap_or(0);
                        if level == 0 {
                            self.set_world_block_in(&dim, bp, 0).await;
                            let filled = if bname.as_deref() == Some("minecraft:water") {
                                "minecraft:water_bucket"
                            } else {
                                "minecraft:lava_bucket"
                            };
                            self.replace_bucket_item(entity_id, slot, is_survival, filled);
                            self.send_to(
                                entity_id,
                                OutboundPacket::new(
                                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                                    crate::protocol::packets::encode_block_changed_ack(sequence),
                                ),
                            );
                            return;
                        }
                    } else if light_table.is_solid(state) {
                        break;
                    }
                } else if light_table.is_solid(state) {
                    if let Some(target_bp) = prev_bp {
                        let target_state = self.get_world_block_in(&dim, target_bp).await;
                        if !light_table.is_solid(target_state) {
                            let fluid_name = if name == "minecraft:water_bucket" {
                                "minecraft:water"
                            } else {
                                "minecraft:lava"
                            };
                            if let Some(fluid_state) = regs.block_state_id(fluid_name) {
                                self.set_world_block_in(&dim, target_bp, fluid_state).await;
                                self.replace_bucket_item(
                                    entity_id,
                                    slot,
                                    is_survival,
                                    "minecraft:bucket",
                                );
                                self.send_to(
                                    entity_id,
                                    OutboundPacket::new(
                                        ids::PLAY_CB_BLOCK_CHANGED_ACK,
                                        crate::protocol::packets::encode_block_changed_ack(
                                            sequence,
                                        ),
                                    ),
                                );
                                return;
                            }
                        }
                    }
                    break;
                }
                prev_bp = Some(bp);
            }
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    crate::protocol::packets::encode_block_changed_ack(sequence),
                ),
            );
            return;
        }

        if name == "minecraft:fishing_rod" {
            self.handle_fishing_rod_use(entity_id, slot);
            return;
        }
        let Some(entity) = self.entities.get_mut(&entity_id) else {
            return;
        };
        let Some(player) = entity.player.as_mut() else {
            return;
        };
        // Loaded crossbow fires immediately on right-click and clears charged state.
        if name == "minecraft:crossbow"
            && stack
                .components
                .custom_data
                .as_ref()
                .and_then(|c| c.get_byte("charged"))
                .is_some_and(|b| b != 0)
        {
            let mut updated = stack.clone();
            if let Some(c) = updated.components.custom_data.as_mut() {
                c.insert("charged", crate::nbt::NbtTag::Byte(0));
            }
            if let Some(p) = self
                .entities
                .get_mut(&entity_id)
                .and_then(|e| e.player.as_mut())
            {
                p.inventory.set(slot, updated);
            }
            self.sync_inventory(entity_id);
            self.spawn_projectile(
                Some(entity_id),
                crate::entity::ProjectileKind::Arrow,
                3.15,
                9.0,
                None,
            );
            return;
        }
        if name == "minecraft:firework_rocket" && player.fall_flying {
            let yaw_rad = f64::from(entity.transform.yaw).to_radians();
            let pitch_rad = f64::from(entity.transform.pitch).to_radians();
            let look = crate::core::Vec3::new(
                -yaw_rad.sin() * pitch_rad.cos(),
                -pitch_rad.sin(),
                yaw_rad.cos() * pitch_rad.cos(),
            );
            let boost = crate::core::Vec3::new(look.x * 1.5, look.y * 1.5, look.z * 1.5);
            entity.velocity = boost;
            if player.game_mode == GameMode::Survival {
                let mut new_stack = stack.clone();
                new_stack.split(1);
                player.inventory.set(slot, new_stack);
            }
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_ENTITY_MOTION,
                    crate::protocol::packets::encode_set_entity_motion(entity_id, boost),
                ),
            );
            self.sync_inventory(entity_id);
            return;
        }
        let props = crate::core::GameplayTables::global().item_props(stack.item_id);
        let throwable = match name.as_str() {
            "minecraft:snowball" => Some(crate::entity::ProjectileKind::Snowball),
            "minecraft:egg" => Some(crate::entity::ProjectileKind::Egg),
            "minecraft:ender_pearl" => Some(crate::entity::ProjectileKind::EnderPearl),
            "minecraft:splash_potion" => Some(crate::entity::ProjectileKind::SplashPotion),
            _ => None,
        };
        if let Some(kind) = throwable {
            let potion = stack.components.potion_id.clone();
            let survival = player.game_mode == crate::entity::GameMode::Survival;
            if survival {
                let mut new_stack = stack.clone();
                new_stack.split(1);
                player.inventory.set(slot, new_stack.clone());
                let state_id = player.inventory.next_state_id();
                let pkt = crate::protocol::packets::encode_container_set_slot(
                    0,
                    state_id,
                    slot as i16,
                    &new_stack,
                );
                let _ = pkt;
            }
            self.spawn_projectile(Some(entity_id), kind, 1.5, 0.0, potion);
            self.sync_inventory(entity_id);
            self.broadcast_player_equipment(entity_id);
            return;
        }
        if name == "minecraft:shield" && player.shield_cooldown_ticks > 0 {
            return;
        }
        let usable = props.eat_ticks > 0
            || props.nutrition > 0
            || matches!(
                name.as_str(),
                "minecraft:shield"
                    | "minecraft:bow"
                    | "minecraft:crossbow"
                    | "minecraft:trident"
                    | "minecraft:potion"
                    | "minecraft:milk_bucket"
            );
        if !usable {
            return;
        }
        player.using_item = Some(crate::entity::UsingItem {
            hand,
            slot,
            item_id: stack.item_id,
            ticks: 0,
        });
        let flag = if hand == 1 { 0x02 } else { 0x01 };
        if let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
            entity_id,
            &[(
                crate::protocol::entity_data::DATA_LIVING_FLAGS,
                crate::protocol::entity_data::EntityDataValue::Byte(flag),
            )],
        ) {
            self.broadcast(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
        }
    }

    pub(super) fn handle_release_use(&mut self, entity_id: EntityId) {
        let using = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .and_then(|p| p.using_item.take());
        if using.is_none() {
            return;
        }
        let flag_pkt = crate::protocol::entity_data::encode_set_entity_data(
            entity_id,
            &[(
                crate::protocol::entity_data::DATA_LIVING_FLAGS,
                crate::protocol::entity_data::EntityDataValue::Byte(0),
            )],
        )
        .map(|body| OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body))
        .ok();
        if let Some(pkt) = flag_pkt {
            self.broadcast(pkt);
        }
        if let Some(using) = using {
            let name = crate::core::GameRegistries::global()
                .items
                .get_key_by_id(using.item_id)
                .map(ToString::to_string)
                .unwrap_or_default();
            if name == "minecraft:bow" && using.ticks >= 3 {
                let charge = (using.ticks.min(20) as f32) / 20.0;
                self.fire_bow_arrow(entity_id, charge, using.hand);
            } else if name == "minecraft:crossbow" && using.ticks >= 5 {
                // Mark crossbow as loaded so next right-click fires it immediately.
                if let Some(p) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
                {
                    let mut xbow = p.inventory.get(using.slot).clone();
                    let mut custom = xbow.components.custom_data.clone().unwrap_or_default();
                    custom.insert("charged", crate::nbt::NbtTag::Byte(1));
                    xbow.components.custom_data = Some(custom);
                    p.inventory.set(using.slot, xbow);
                }
                self.sync_inventory(entity_id);
            } else if name == "minecraft:trident" && using.ticks >= 10 {
                let has_loyalty = self
                    .entities
                    .get(&entity_id)
                    .and_then(|e| e.player.as_ref())
                    .map(|p| {
                        crate::entity::mining::enchantment_level(
                            p.inventory.get(using.slot),
                            "minecraft:loyalty",
                        )
                        .unwrap_or(0)
                            > 0
                    })
                    .unwrap_or(false);
                self.spawn_projectile(
                    Some(entity_id),
                    crate::entity::ProjectileKind::Trident,
                    2.5,
                    8.0,
                    None,
                );
                // Without loyalty, survival players consume the thrown trident.
                if !has_loyalty
                    && let Some(p) = self
                        .entities
                        .get_mut(&entity_id)
                        .and_then(|e| e.player.as_mut())
                    && p.game_mode == GameMode::Survival
                {
                    let mut st = p.inventory.get(using.slot).clone();
                    st.split(1);
                    p.inventory.set(using.slot, st);
                    self.sync_inventory(entity_id);
                }
            }
        }
    }

    pub(super) fn fire_bow_arrow(&mut self, entity_id: EntityId, charge: f32, hand: i32) {
        let charge = charge.clamp(0.0, 1.0);
        let (bow_slot, bow_stack, is_survival) = {
            let Some(player) = self
                .entities
                .get(&entity_id)
                .and_then(|e| e.player.as_ref())
            else {
                return;
            };
            let slot = if hand == 1 {
                OFFHAND_SLOT
            } else {
                player.inventory.selected_slot_index()
            };
            (
                slot,
                player.inventory.get(slot).clone(),
                player.game_mode == GameMode::Survival,
            )
        };
        let power_lvl =
            crate::entity::mining::enchantment_level(&bow_stack, "minecraft:power").unwrap_or(0);
        let infinity = crate::entity::mining::enchantment_level(&bow_stack, "minecraft:infinity")
            .is_some_and(|l| l > 0);
        if is_survival {
            let arrow_id = crate::core::GameRegistries::global().item_id("minecraft:arrow");
            if let Some(aid) = arrow_id
                && let Some(player) = self
                    .entities
                    .get_mut(&entity_id)
                    .and_then(|e| e.player.as_mut())
            {
                let found_slot = (0..crate::entity::PLAYER_INVENTORY_SLOTS)
                    .find(|&idx| player.inventory.get(idx).item_id == aid);
                let Some(arrow_slot) = found_slot else {
                    if !infinity {
                        return;
                    }
                    // Infinity still requires at least 1 arrow in vanilla, unless none needed
                    return;
                };
                if !infinity {
                    let mut arrow_stack = player.inventory.get(arrow_slot).clone();
                    arrow_stack.split(1);
                    player.inventory.set(arrow_slot, arrow_stack);
                }
            }
            self.damage_inventory_slot(entity_id, Some(bow_slot), 1);
            self.sync_inventory(entity_id);
        }
        let speed = f64::from(charge.max(0.1)) * 3.0;
        let power_mult = if power_lvl > 0 {
            1.0 + 0.25 * f32::from(power_lvl + 1)
        } else {
            1.0
        };
        let damage = (charge * 6.0 * power_mult).max(1.0);
        self.spawn_projectile(
            Some(entity_id),
            crate::entity::ProjectileKind::Arrow,
            speed,
            damage,
            None,
        );
    }

    pub(super) fn tick_player_survival(&mut self) {
        use crate::entity::ActiveEffect;
        use crate::entity::hunger;
        let ids: Vec<EntityId> = self
            .entities
            .values()
            .filter(|e| e.player.is_some())
            .map(|e| e.id)
            .collect();
        let mut health_packets: Vec<(EntityId, Vec<u8>)> = Vec::new();
        let mut expired_effects: Vec<(EntityId, u32)> = Vec::new();
        let mut pose_updates: Vec<EntityId> = Vec::new();
        let mut starve_ids: Vec<EntityId> = Vec::new();
        let mut cancel_use: Vec<EntityId> = Vec::new();
        let mut completed_use: Vec<(EntityId, usize, Vec<u8>)> = Vec::new();
        let mut potion_uses: Vec<(EntityId, Option<String>)> = Vec::new();
        let mut periodic_effects: Vec<(EntityId, String, i32)> = Vec::new();
        let mut elytra_damage_ids: Vec<EntityId> = Vec::new();
        let mut overworld_players = 0usize;
        let mut overworld_sleeping_ready = 0usize;
        let mut sleeping_ids: Vec<EntityId> = Vec::new();

        for id in ids {
            let Some(entity) = self.entities.get_mut(&id) else {
                continue;
            };
            let is_overworld = entity.dimension == crate::world::DIM_OVERWORLD;
            let on_ground = entity.transform.on_ground;
            let Some(player) = entity.player.as_mut() else {
                continue;
            };
            player.ticks_since_last_attack = player.ticks_since_last_attack.saturating_add(1);
            player.shield_cooldown_ticks = player.shield_cooldown_ticks.saturating_sub(1);

            // Sleep progression
            if is_overworld {
                overworld_players += 1;
                if player.sleeping_pos.is_some() {
                    player.sleep_ticks = player.sleep_ticks.saturating_add(1);
                    sleeping_ids.push(id);
                    if player.sleep_ticks >= 100 {
                        overworld_sleeping_ready += 1;
                    }
                }
            }

            // Elytra gliding physics & durability tick
            if player.fall_flying {
                if on_ground || player.flying {
                    player.fall_flying = false;
                    player.fall_flying_ticks = 0;
                    pose_updates.push(id);
                } else {
                    player.fall_flying_ticks = player.fall_flying_ticks.saturating_add(1);
                    if player.fall_flying_ticks.is_multiple_of(20)
                        && matches!(player.game_mode, GameMode::Survival | GameMode::Adventure)
                    {
                        elytra_damage_ids.push(id);
                    }
                    if let Some(living) = entity.living.as_mut() {
                        living.fall_distance = 0.0;
                    }
                }
            }

            // Status effect duration countdown.
            let mut retained: Vec<ActiveEffect> = Vec::with_capacity(player.effects.len());
            for mut effect in player.effects.drain(..) {
                if effect.tick() {
                    if effect.duration > 0
                        && let Some(name) =
                            crate::core::GameplayTables::global().mob_effect_name(effect.effect_id)
                    {
                        let interval = (50 >> effect.amplifier.clamp(0, 6)).max(1);
                        if effect.duration % interval == 0 {
                            periodic_effects.push((id, name.to_owned(), effect.amplifier));
                        }
                    }
                    retained.push(effect);
                } else {
                    expired_effects.push((id, effect.effect_id));
                }
            }
            player.effects = retained;

            // Active item use (eating/bow/shield).
            if let Some(mut using) = player.using_item.take() {
                let stack = player.inventory.get(using.slot).clone();
                if stack.is_empty() || stack.item_id != using.item_id {
                    cancel_use.push(id);
                } else {
                    using.ticks = using.ticks.saturating_add(1);
                    let props = crate::core::GameplayTables::global().item_props(stack.item_id);
                    let name = crate::core::GameRegistries::global()
                        .items
                        .get_key_by_id(stack.item_id)
                        .map(ToString::to_string)
                        .unwrap_or_default();
                    let finish = ((props.nutrition > 0 || name.contains("potion"))
                        && props.eat_ticks > 0
                        && using.ticks >= u32::from(props.eat_ticks))
                        || (name == "minecraft:milk_bucket" && using.ticks >= 32);
                    if finish {
                        if name == "minecraft:milk_bucket" {
                            let cleared: Vec<u32> =
                                player.effects.drain(..).map(|ef| ef.effect_id).collect();
                            for eid in cleared {
                                expired_effects.push((id, eid));
                            }
                            if matches!(player.game_mode, GameMode::Survival | GameMode::Adventure)
                                && let Some(bucket) = ItemStack::from_name("minecraft:bucket", 1)
                            {
                                player.inventory.set(using.slot, bucket.clone());
                                let state_id = player.inventory.next_state_id();
                                let slot_pkt = crate::protocol::packets::encode_container_set_slot(
                                    0,
                                    state_id,
                                    using.slot as i16,
                                    &bucket,
                                );
                                completed_use.push((id, using.slot, slot_pkt));
                            }
                            continue;
                        }
                        let living = entity.living.get_or_insert_with(Default::default);
                        if props.nutrition > 0 {
                            hunger::eat_food(living, props.nutrition, props.saturation);
                        }
                        let consumes_item =
                            matches!(player.game_mode, GameMode::Survival | GameMode::Adventure);
                        let mut new_stack = stack.clone();
                        if consumes_item {
                            new_stack.split(1);
                            if name == "minecraft:potion"
                                && let Some(bottle) =
                                    ItemStack::from_name("minecraft:glass_bottle", 1)
                            {
                                if new_stack.is_empty() {
                                    new_stack = bottle;
                                } else {
                                    let _ = player.inventory.add_item(bottle);
                                }
                            }
                            player.inventory.set(using.slot, new_stack.clone());
                        }
                        let state_id = player.inventory.next_state_id();
                        let slot_pkt = crate::protocol::packets::encode_container_set_slot(
                            0,
                            state_id,
                            using.slot as i16,
                            &new_stack,
                        );
                        completed_use.push((id, using.slot, slot_pkt));
                        let health_pkt = crate::protocol::packets::encode_set_health(
                            living.health,
                            living.food,
                            living.saturation,
                        );
                        health_packets.push((id, health_pkt));
                        // Potion effect application hook.
                        if name.contains("potion") {
                            potion_uses.push((id, stack.components.potion_id.clone()));
                        }
                    } else {
                        player.using_item = Some(using);
                    }
                }
            }

            let Some(living) = entity.living.as_mut() else {
                continue;
            };
            let mut health_changed = false;
            while living.exhaustion >= hunger::EXHAUSTION_THRESHOLD {
                hunger::add_exhaustion(living, 0.0);
                health_changed = true;
            }
            if let Some(interval) = hunger::regen_interval(living.food, living.saturation) {
                player.regen_timer = player.regen_timer.saturating_add(1);
                if player.regen_timer >= interval {
                    player.regen_timer = 0;
                    if living.health < living.max_health && living.health > 0.0 {
                        living.health = (living.health + 1.0).min(living.max_health);
                        hunger::add_exhaustion(living, 6.0);
                        health_changed = true;
                    }
                }
            } else {
                player.regen_timer = 0;
            }
            if hunger::should_starve(living, &mut player.starve_timer) && living.health > 1.0 {
                starve_ids.push(id);
            }
            if living.food <= 6 && player.sprinting {
                player.sprinting = false;
                pose_updates.push(id);
            }
            if health_changed {
                health_packets.push((
                    id,
                    crate::protocol::packets::encode_set_health(
                        living.health,
                        living.food,
                        living.saturation,
                    ),
                ));
            }
        }

        let mut wither_targets = Vec::new();
        for (id, name, amplifier) in periodic_effects {
            match name.as_str() {
                "minecraft:regeneration" => {
                    let (health, food, sat) = {
                        let Some(entity) = self.entities.get_mut(&id) else {
                            continue;
                        };
                        let Some(living) = entity.living.as_mut() else {
                            continue;
                        };
                        living.health = (living.health + 1.0).min(living.max_health);
                        (living.health, living.food, living.saturation)
                    };
                    self.send_to(
                        id,
                        OutboundPacket::new(
                            ids::PLAY_CB_SET_HEALTH,
                            crate::protocol::packets::encode_set_health(health, food, sat),
                        ),
                    );
                }
                "minecraft:poison" => {
                    let (health, food, sat) = {
                        let Some(entity) = self.entities.get_mut(&id) else {
                            continue;
                        };
                        let Some(living) = entity.living.as_mut() else {
                            continue;
                        };
                        if living.health > 1.0 {
                            living.health =
                                (living.health - f32::from((amplifier + 1).min(4) as i8)).max(1.0);
                        }
                        (living.health, living.food, living.saturation)
                    };
                    self.send_to(
                        id,
                        OutboundPacket::new(
                            ids::PLAY_CB_SET_HEALTH,
                            crate::protocol::packets::encode_set_health(health, food, sat),
                        ),
                    );
                }
                "minecraft:wither" => wither_targets.push((id, amplifier)),
                "minecraft:hunger" => {
                    if let Some(living) = self.entities.get_mut(&id).and_then(|e| e.living.as_mut())
                    {
                        crate::entity::hunger::add_exhaustion(living, 0.5);
                    }
                }
                _ => {}
            }
        }
        for (id, amplifier) in wither_targets {
            self.hurt(
                id,
                None,
                crate::api::DamageKind::Generic,
                (amplifier + 1).max(1) as f32,
            );
        }
        for (id, body) in health_packets {
            self.send_to(id, OutboundPacket::new(ids::PLAY_CB_SET_HEALTH, body));
        }
        for (id, effect_id) in expired_effects {
            let pkt = OutboundPacket::new(
                ids::PLAY_CB_REMOVE_MOB_EFFECT,
                crate::protocol::packets::encode_remove_mob_effect(id, effect_id),
            );
            self.broadcast(pkt);
        }
        for id in cancel_use {
            if let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
                id,
                &[(
                    crate::protocol::entity_data::DATA_LIVING_FLAGS,
                    crate::protocol::entity_data::EntityDataValue::Byte(0),
                )],
            ) {
                self.broadcast(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
            }
        }
        for (id, potion) in potion_uses {
            self.apply_potion_effects_for_use(id, potion);
        }
        for (id, _slot, slot_pkt) in completed_use {
            self.send_to(
                id,
                OutboundPacket::new(ids::PLAY_CB_CONTAINER_SET_SLOT, slot_pkt),
            );
            self.broadcast(OutboundPacket::new(
                ids::PLAY_CB_ENTITY_EVENT,
                crate::protocol::packets::encode_entity_event(id, 9),
            ));
            if let Some(sound_id) =
                crate::core::GameplayTables::global().sound_event_id("minecraft:entity.player.burp")
            {
                let pos = self.player_pos(id);
                self.broadcast(OutboundPacket::new(
                    ids::PLAY_CB_SOUND,
                    crate::protocol::packets::encode_sound(sound_id, 0, pos, 0.5, 1.0, 0),
                ));
            }
            self.broadcast_player_equipment(id);
            if let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
                id,
                &[(
                    crate::protocol::entity_data::DATA_LIVING_FLAGS,
                    crate::protocol::entity_data::EntityDataValue::Byte(0),
                )],
            ) {
                self.broadcast(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
            }
        }
        for id in starve_ids {
            self.hurt(id, None, crate::api::DamageKind::Generic, 1.0);
        }
        for id in pose_updates {
            if let Some(entries) = self.player_pose_entries(id) {
                let body = crate::protocol::entity_data::encode_set_entity_data(id, &entries)
                    .unwrap_or_default();
                self.broadcast(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
            }
        }
        for id in elytra_damage_ids {
            self.damage_inventory_slot(id, Some(6), 1);
            let broken_or_low = self
                .entities
                .get(&id)
                .and_then(|e| e.player.as_ref())
                .is_none_or(|p| {
                    let chest = p.inventory.get(6);
                    if chest.is_empty() {
                        return true;
                    }
                    let max_dmg = chest
                        .components
                        .max_damage
                        .or_else(|| chest.max_damage())
                        .unwrap_or(432);
                    chest.components.damage.unwrap_or(0) >= max_dmg - 1
                });
            if broken_or_low {
                if let Some(p) = self.entities.get_mut(&id).and_then(|e| e.player.as_mut()) {
                    p.fall_flying = false;
                    p.fall_flying_ticks = 0;
                }
                if let Some(entries) = self.player_pose_entries(id) {
                    let body = crate::protocol::entity_data::encode_set_entity_data(id, &entries)
                        .unwrap_or_default();
                    self.broadcast(OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body));
                }
            }
        }
        // Night skip when all overworld players have slept >= 100 ticks.
        if overworld_players > 0 && overworld_sleeping_ready == overworld_players {
            let next_morning = ((self.day_time / 24000) + 1) * 24000;
            self.day_time = next_morning;
            if self.level_data.raining {
                self.set_weather(false, false, 24000);
            }
            self.broadcast_in_dimension(
                crate::world::DIM_OVERWORLD,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_TIME,
                    crate::protocol::packets::encode_set_time(
                        self.current_tick as i64,
                        self.day_time,
                        1.0,
                    ),
                ),
            );
            for sid in sleeping_ids {
                if let Some(p) = self.entities.get_mut(&sid).and_then(|e| e.player.as_mut()) {
                    p.sleeping_pos = None;
                    p.sleep_ticks = 0;
                }
                if let Ok(body) = encode_set_entity_data(
                    sid,
                    &[(
                        crate::protocol::entity_data::DATA_SLEEPING_POS,
                        EntityDataValue::OptionalBlockPos(None),
                    )],
                ) {
                    self.broadcast_in_dimension(
                        crate::world::DIM_OVERWORLD,
                        OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                    );
                }
                if let Some(entries) = self.player_pose_entries(sid) {
                    if let Ok(body) = encode_set_entity_data(sid, &entries) {
                        self.broadcast_in_dimension(
                            crate::world::DIM_OVERWORLD,
                            OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                        );
                    }
                }
            }
        }
    }

    pub(super) async fn handle_player_interact(
        &mut self,
        entity_id: EntityId,
        target_id: EntityId,
        hand: i32,
    ) {
        use crate::core::GameRegistries;
        use crate::entity::{EntityKind, ItemStack, MobKind};

        // 0a. Right-clicking a rideable vehicle mounts it.
        if self
            .entities
            .get(&target_id)
            .is_some_and(|e| e.kind == EntityKind::Vehicle)
        {
            self.mount_vehicle(entity_id, target_id);
            return;
        }

        // 0b. Right-clicking a Villager opens MerchantMenu trading GUI.
        if self
            .entities
            .get(&target_id)
            .and_then(|e| e.mob.as_ref())
            .is_some_and(|m| m.mob_kind == MobKind::Villager)
        {
            self.open_villager_merchant(entity_id, target_id).await;
            return;
        }

        let held_info = self
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| {
                let slot = if hand == 1 {
                    OFFHAND_SLOT
                } else {
                    p.inventory.selected_slot_index()
                };
                let stack = p.inventory.get(slot);
                (!stack.is_empty()).then_some((slot, stack.item_id))
            });
        let Some((held_slot, item_id)) = held_info else {
            return;
        };
        let regs = GameRegistries::global();
        let Some(item_ident) = regs.items.get_key_by_id(item_id) else {
            return;
        };
        let item_name_owned = item_ident.to_string();
        let item_name = item_name_owned.as_str();
        let Some((target_dim, target_pos, mob_kind, is_baby, sheared)) =
            self.entities.get(&target_id).and_then(|e| {
                let m = e.mob.as_ref()?;
                Some((
                    e.dimension.clone(),
                    e.transform.position,
                    m.mob_kind,
                    m.is_baby,
                    m.sheared,
                ))
            })
        else {
            return;
        };

        // 0c. Tamed Wolf/Cat sitting toggle (empty hand or non-taming item by owner).
        let player_uuid = self.entities.get(&entity_id).map(|e| e.uuid);
        if let Some(puuid) = player_uuid
            && let Some(mob) = self
                .entities
                .get_mut(&target_id)
                .and_then(|e| e.mob.as_mut())
            && matches!(mob.mob_kind, MobKind::Wolf | MobKind::Cat)
            && mob.owner_uuid == Some(puuid)
        {
            mob.sitting = !mob.sitting;
            return;
        }

        // 1. Piglin bartering with gold_ingot -> drops ender_pearl
        if mob_kind == MobKind::Piglin && item_name == "minecraft:gold_ingot" {
            self.consume_held_item(entity_id, held_slot);
            if let Some(pearl_id) = regs.item_id("minecraft:ender_pearl") {
                self.spawn_item_entity_in(&target_dim, ItemStack::new(pearl_id, 1), target_pos, 10);
            }
            return;
        }

        // 1b. Taming Wolf with bone / Cat with raw fish.
        if (mob_kind == MobKind::Wolf && item_name == "minecraft:bone")
            || (mob_kind == MobKind::Cat
                && matches!(item_name, "minecraft:cod" | "minecraft:salmon"))
        {
            self.consume_held_item(entity_id, held_slot);
            if let Some(puuid) = player_uuid
                && let Some(mob) = self
                    .entities
                    .get_mut(&target_id)
                    .and_then(|e| e.mob.as_mut())
            {
                mob.owner_uuid = Some(puuid);
                mob.persistence_required = true;
            }
            return;
        }

        // 1c. Attaching/detaching Lead on a passive or tameable mob.
        if item_name == "minecraft:lead" {
            let mut consume = false;
            if let Some(mob) = self
                .entities
                .get_mut(&target_id)
                .and_then(|e| e.mob.as_mut())
            {
                if mob.leashed_to == Some(entity_id) {
                    mob.leashed_to = None;
                } else {
                    mob.leashed_to = Some(entity_id);
                    mob.persistence_required = true;
                    consume = true;
                }
            }
            if consume {
                self.consume_held_item(entity_id, held_slot);
            }
            return;
        }

        // 2. Shearing a sheep -> drops white_wool
        if mob_kind == MobKind::Sheep && !is_baby && !sheared && item_name == "minecraft:shears" {
            if let Some(m) = self
                .entities
                .get_mut(&target_id)
                .and_then(|e| e.mob.as_mut())
            {
                m.sheared = true;
            }
            if let Some(wool_id) = regs.item_id("minecraft:white_wool") {
                self.spawn_item_entity_in(&target_dim, ItemStack::new(wool_id, 2), target_pos, 10);
            }
            return;
        }

        // 3. Feeding / breeding passive animals (marks persistent + spawns baby if partner in love)
        if !is_baby && mob_kind.tempt_item_names().contains(&item_name) {
            self.consume_held_item(entity_id, held_slot);
            if let Some(m) = self
                .entities
                .get_mut(&target_id)
                .and_then(|e| e.mob.as_mut())
            {
                m.love_ticks = 600;
                m.persistence_required = true;
            }
            // Check for another nearby adult of same kind in love
            let partner_id = self
                .entities
                .values()
                .find(|e| {
                    e.id != target_id
                        && e.dimension == target_dim
                        && e.transform.position.distance_squared(target_pos) <= 64.0
                        && e.mob.as_ref().is_some_and(|m| {
                            m.mob_kind == mob_kind && !m.is_baby && m.love_ticks > 0
                        })
                })
                .map(|e| e.id);
            if let Some(pid) = partner_id {
                if let Some(m) = self.entities.get_mut(&pid).and_then(|e| e.mob.as_mut()) {
                    m.love_ticks = 0;
                }
                if let Some(m) = self
                    .entities
                    .get_mut(&target_id)
                    .and_then(|e| e.mob.as_mut())
                {
                    m.love_ticks = 0;
                }
                self.spawn_baby_mob(&target_dim, mob_kind, target_pos);
                self.spawn_experience_orbs(&target_dim, target_pos, 3);
            }
        }
    }

    fn consume_held_item(&mut self, entity_id: EntityId, slot: usize) {
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            && player.game_mode != crate::entity::GameMode::Creative
        {
            let mut stack = player.inventory.get(slot).clone();
            if stack.count > 1 {
                stack.count -= 1;
                player.inventory.set(slot, stack);
            } else {
                player
                    .inventory
                    .set(slot, crate::entity::ItemStack::empty());
            }
        }
        self.sync_inventory(entity_id);
    }
}

impl ServerLevel {
    pub(super) fn handle_swap_hands(&mut self, entity_id: EntityId) {
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            let main = player.inventory.selected_slot_index();
            let a = player.inventory.get(main).clone();
            let b = player.inventory.get(OFFHAND_SLOT).clone();
            player.inventory.set(main, b);
            player.inventory.set(OFFHAND_SLOT, a);
        }
        self.sync_inventory(entity_id);
        self.broadcast_player_equipment(entity_id);
    }
}
