//! Player metadata, pose, equipment and ability synchronization (Phase 5 Steps 3-4).

use crate::core::Vec3;
use crate::entity::{
    Ageable, EntityId, EntityIdentity, GameMode, ItemStack, Leashable, LivingStats, MobCore,
    OFFHAND_SLOT, PlayerState, SheepState, Tameable, Transform, VehicleData, VehicleKind, Velocity,
};
use crate::protocol::entity_data::{
    DATA_MAIN_HAND, DATA_POSE, DATA_SHARED_FLAGS, DATA_SKIN_PARTS, EntityDataValue,
    encode_set_entity_data, encode_set_equipment,
};
use crate::protocol::packets::{encode_set_held_slot, encode_swing_animation, ids};

use super::{OutboundPacket, ServerLevel};

impl ServerLevel {
    pub(in crate::server) fn sync_player_abilities(&self, id: EntityId) {
        if let Some(player) = self.entities.player(id) {
            let body = crate::server::command::ability_packet(
                player.game_mode,
                player.flying,
                player.ability_speeds,
            );
            self.send_to(id, OutboundPacket::new(ids::PLAY_CB_PLAYER_ABILITIES, body));
        }
    }

    /// Sends any non-default persisted player state (game mode, abilities, position, health, XP,
    /// active effects) after initial join packets when restored from `playerdata/<uuid>.dat`.
    pub(super) fn sync_restored_player_state(&mut self, entity_id: EntityId) {
        let Some((mode, living, xp, effects)) = self
            .entities
            .query_one::<(Option<&LivingStats>, &PlayerState)>(entity_id)
            .get()
            .ok()
            .map(|(living, player)| {
                (
                    player.game_mode,
                    living.copied(),
                    (player.xp_progress, player.xp_level, player.total_xp),
                    player.effects.clone(),
                )
            })
        else {
            return;
        };

        if mode != GameMode::Creative {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_GAME_EVENT,
                    crate::protocol::packets::encode_game_event(3, mode.as_f32()),
                ),
            );
        }
        if mode != GameMode::Creative
            || self
                .entities
                .player(entity_id)
                .is_some_and(|p| p.flying || p.ability_speeds != Default::default())
        {
            self.sync_player_abilities(entity_id);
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
        self.with_player(entity_id, |player| {
            let inv = &player.inventory;
            vec![
                (0, inv.held_item().clone()),
                (1, inv.get(OFFHAND_SLOT).clone()),
                (2, inv.get(8).clone()), // feet
                (3, inv.get(7).clone()), // legs
                (4, inv.get(6).clone()), // chest
                (5, inv.get(5).clone()), // head
            ]
        })
        .unwrap_or_default()
    }

    pub(super) fn broadcast_player_equipment(&mut self, entity_id: EntityId) {
        let Some(dim) = self
            .entities
            .identity(entity_id)
            .map(|ident| ident.dimension.clone())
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
        // The client applies main-hand equipment to its *current* selected slot, so
        // routine updates must not reach self (local inventory packets carry absolute
        // slot indices). Join/respawn explicitly resend self equipment for the model.
        self.broadcast_to_observers(&dim, entity_id, false, pkt);
    }

    pub(super) fn broadcast_player_equipment_to_others(&mut self, entity_id: EntityId) {
        self.broadcast_player_equipment(entity_id);
    }

    /// Sync local metadata and equipment to the player's own client.
    /// Vanilla tracks the player entity on their own connection, so own skin layers
    /// (`DATA_SKIN_PARTS`), pose and equipment must reach the local player as well.
    pub(super) fn sync_player_metadata_to_self(&mut self, entity_id: EntityId) {
        let Some(entries) = self.player_metadata_entries(entity_id) else {
            return;
        };
        self.broadcast_player_metadata(entity_id, &entries);
        let Some(player) = self.entities.player(entity_id) else {
            return;
        };
        // On join and respawn the client must select the saved slot before
        // applying the main-hand entry of the equipment packet.
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_SET_HELD_SLOT,
                encode_set_held_slot(player.inventory.selected_hotbar),
            ),
        );
        let slots = self.player_equipment(entity_id);
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_SET_EQUIPMENT,
                encode_set_equipment(entity_id, &slots),
            ),
        );
    }

    fn player_metadata_entries(&self, entity_id: EntityId) -> Option<Vec<(u8, EntityDataValue)>> {
        let mut q = self
            .entities
            .query_one::<(Option<&LivingStats>, &PlayerState)>(entity_id);
        let (living, player) = q.get().ok()?;
        let on_fire = living.is_some_and(|l| l.fire_ticks > 0);
        let use_flags = self.item_use(entity_id).map_or(0, |s| s.living_flags());
        Some(vec![
            (
                DATA_SHARED_FLAGS,
                EntityDataValue::Byte(player.shared_flags(on_fire)),
            ),
            (DATA_POSE, EntityDataValue::Pose(player.pose())),
            (
                crate::protocol::entity_data::DATA_LIVING_FLAGS,
                EntityDataValue::Byte(use_flags),
            ),
            (DATA_SKIN_PARTS, EntityDataValue::Byte(player.skin_parts)),
            (
                DATA_MAIN_HAND,
                EntityDataValue::HumanoidArm(player.main_hand),
            ),
            super::parrot_ai::shoulder_entry(player, 0),
            super::parrot_ai::shoulder_entry(player, 1),
        ])
    }

    pub(super) fn broadcast_player_metadata(
        &mut self,
        entity_id: EntityId,
        entries: &[(u8, EntityDataValue)],
    ) {
        let Some(dim) = self
            .entities
            .identity(entity_id)
            .map(|ident| ident.dimension.clone())
        else {
            return;
        };
        let Ok(body) = encode_set_entity_data(entity_id, entries) else {
            return;
        };
        let pkt = OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body);
        self.broadcast_to_observers(&dim, entity_id, true, pkt);
    }

    fn player_pose_entries(&self, entity_id: EntityId) -> Option<Vec<(u8, EntityDataValue)>> {
        let mut q = self
            .entities
            .query_one::<(Option<&LivingStats>, &PlayerState)>(entity_id);
        let (living, player) = q.get().ok()?;
        let on_fire = living.is_some_and(|l| l.fire_ticks > 0);
        Some(vec![
            (
                DATA_SHARED_FLAGS,
                EntityDataValue::Byte(player.shared_flags(on_fire)),
            ),
            (DATA_POSE, EntityDataValue::Pose(player.pose())),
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
            let Some((ident, player)) = self
                .entities
                .query_one_mut::<(&EntityIdentity, &mut PlayerState)>(entity_id)
            else {
                // May arrive before `PlayerJoin`; buffered until join consumes it.
                self.pending_player_client_info
                    .insert(entity_id, (skin_parts, main_hand));
                return;
            };
            player.skin_parts = skin_parts;
            player.main_hand = main_hand;
            let dim = ident.dimension.clone();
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
                .update_player_view(entity_id, center, new_vd, &self.net, self.current_tick);
        }
    }

    /// Updates a player's sprinting state and broadcasts pose metadata if it changed.
    pub(super) fn set_player_sprinting(&mut self, entity_id: EntityId, sprinting: bool) {
        let changed = if let Some(player) = self.entities.player_mut(entity_id) {
            let changed = player.sprinting != sprinting;
            if changed {
                player.sprinting = sprinting;
            }
            changed
        } else {
            false
        };
        if changed && let Some(entries) = self.player_pose_entries(entity_id) {
            self.broadcast_player_metadata(entity_id, &entries);
        }
    }

    pub(super) fn handle_player_input(&mut self, entity_id: EntityId, flags: u8) {
        let Some(player) = self.entities.player_mut(entity_id) else {
            return;
        };
        let sneaking = flags & 0x20 != 0;
        let sprinting = flags & 0x40 != 0;
        if sneaking && player.riding_vehicle_id.is_some() {
            self.dismount_entity(entity_id);
        }
        let Some(player) = self.entities.player_mut(entity_id) else {
            return;
        };
        let vehicle_id = player.riding_vehicle_id;
        let changed = player.sneaking != sneaking || player.sprinting != sprinting;
        if changed {
            player.sneaking = sneaking;
            player.sprinting = sprinting;
        }
        if changed && let Some(entries) = self.player_pose_entries(entity_id) {
            self.broadcast_player_metadata(entity_id, &entries);
        }
        if let Some(id) = vehicle_id
            && let Some(mut state) = self
                .entities
                .get_comp_mut::<crate::entity::components::NautilusState>(id)
        {
            state.input = flags;
        }
        if let Some(id) = vehicle_id
            && self
                .entities
                .get_comp::<crate::entity::MobMount>(id)
                .is_some_and(|m| m.passenger_id == Some(entity_id))
            && let Some(mut g) = self
                .entities
                .get_comp_mut::<crate::entity::components::HappyGhastState>(id)
        {
            g.input = flags;
        }
        if let Some(id) = vehicle_id
            && self
                .entities
                .get_comp::<crate::entity::MobMount>(id)
                .is_some_and(|m| m.passenger_id == Some(entity_id))
            && let Some(mut c) = self
                .entities
                .get_comp_mut::<crate::entity::components::CamelState>(id)
        {
            c.input = flags;
        }
        if let Some(id) = vehicle_id
            && let Some(h) = self
                .entities
                .query_one_mut::<&mut crate::entity::components::EquineState>(id)
        {
            h.input = flags;
        }
        if let Some(vehicle_id) = vehicle_id
            && let Some(v) = self.entities.query_one_mut::<&mut VehicleData>(vehicle_id)
        {
            v.input_forward = flags & 0x01 != 0;
            v.input_backward = flags & 0x02 != 0;
            v.input_left = flags & 0x04 != 0;
            v.input_right = flags & 0x08 != 0;
            v.input_jump = flags & 0x10 != 0;
        }
    }

    pub(super) fn handle_player_command_state(
        &mut self,
        entity_id: EntityId,
        action: i32,
        data: i32,
    ) {
        let mut wake_up = false;
        let mut horse_jump = None;
        {
            let Some((tf, player, collider, identity)) = self.entities.query_one_mut::<(
                &Transform,
                &mut PlayerState,
                &crate::entity::Collider,
                &EntityIdentity,
            )>(entity_id) else {
                return;
            };
            let on_ground = tf.on_ground;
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
                3 => {
                    // START_RIDING_JUMP: snapshot the charge scale; the horse
                    // executes it on its next grounded tick.
                    if data > 0 {
                        horse_jump = Some(if data >= 90 {
                            1.0
                        } else {
                            0.4 + 0.4 * data as f32 / 90.0
                        });
                    }
                }
                4 => {}
                6 => {
                    use crate::entity::physics::{Fluid, body_fluid};
                    // Paper checks liquid only on start. A rejected request stops gliding.
                    player.fall_flying = !player.fall_flying && player.can_glide(on_ground) && {
                        let mut caches =
                            super::world_sim::DimChunkCache::new(&self.dimensions, &self.chunks);
                        let cache = caches.for_dim(&identity.dimension);
                        matches!(
                            body_fluid(collider.bounding_box(tf.position), |pos| cache
                                .get_block(pos)),
                            Fluid::Dry
                        )
                    };
                    player.fall_flying_ticks = 0;
                    player.glide_step = None;
                }
                _ => {}
            }
        }
        if let Some(scale) = horse_jump
            && let Some(id) = self
                .entities
                .player(entity_id)
                .and_then(|p| p.riding_vehicle_id)
            && let Some(mut state) = self
                .entities
                .get_comp_mut::<crate::entity::components::NautilusState>(id)
            && state.saddle.is_some()
            && state.dash == 0
        {
            state.jump = scale;
        }
        if let Some(scale) = horse_jump
            && let Some(id) = self
                .entities
                .player(entity_id)
                .and_then(|p| p.riding_vehicle_id)
            && self
                .entities
                .get_comp::<crate::entity::MobMount>(id)
                .is_some_and(|m| m.passenger_id == Some(entity_id))
            && let Some(mut c) = self
                .entities
                .get_comp_mut::<crate::entity::components::CamelState>(id)
            && c.saddle.is_some()
            && c.dash_cooldown == 0
            && !c.refuse_to_move(self.current_tick as i64)
        {
            c.jump = scale;
        }
        if let Some(scale) = horse_jump
            && let Some(id) = self
                .entities
                .player(entity_id)
                .and_then(|p| p.riding_vehicle_id)
            && let Some(h) = self
                .entities
                .query_one_mut::<&mut crate::entity::components::EquineState>(id)
            && h.tamed
            && h.saddle.is_some()
        {
            h.jump = scale;
        }
        if let Some(scale) = horse_jump
            && let Some(vehicle_id) = self
                .entities
                .player(entity_id)
                .and_then(|p| p.riding_vehicle_id)
            && let Some(v) = self.entities.query_one_mut::<&mut VehicleData>(vehicle_id)
            && v.kind == VehicleKind::Horse
        {
            v.horse_jump_pending = scale;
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
                self.broadcast_to_observers(
                    &dim,
                    entity_id,
                    true,
                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                );
            }
        }
        if let Some(entries) = self.player_pose_entries(entity_id) {
            self.broadcast_player_metadata(entity_id, &entries);
        }
    }

    pub(super) fn handle_player_punch(&mut self, entity_id: EntityId) {
        if let Some(player) = self.entities.player_mut(entity_id) {
            player.ticks_since_last_attack = 0;
        }
        let Some(dim) = self
            .entities
            .identity(entity_id)
            .map(|ident| ident.dimension.clone())
        else {
            return;
        };
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_SWING_ANIMATION,
            encode_swing_animation(entity_id, 0, 1, 6),
        );
        self.broadcast_to_observers(&dim, entity_id, false, pkt);
    }

    pub(super) fn handle_player_abilities(&mut self, entity_id: EntityId, flags: u8) {
        let Some((living, player)) = self
            .entities
            .query_one_mut::<(Option<&mut LivingStats>, &mut PlayerState)>(entity_id)
        else {
            return;
        };
        let can_fly = matches!(player.game_mode, GameMode::Creative | GameMode::Spectator);
        if can_fly {
            player.flying = flags & 0x02 != 0;
        } else {
            player.flying = false;
        }
        if player.flying
            && let Some(living) = living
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
        if !matches!(hand, 0 | 1) || !self.can_act(entity_id) {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    crate::protocol::packets::encode_block_changed_ack(sequence),
                ),
            );
            return;
        }
        let Some((slot, stack, dim, pos, eye_height, game_mode, yaw, pitch, on_cooldown)) = self
            .entities
            .query_one::<(&EntityIdentity, &Transform, &PlayerState)>(entity_id)
            .get()
            .ok()
            .map(|(ident, tf, player)| {
                let slot = if hand == 1 {
                    OFFHAND_SLOT
                } else {
                    player.inventory.selected_slot_index()
                };
                let stack = player.inventory.get(slot).clone();
                (
                    slot,
                    stack.clone(),
                    ident.dimension.clone(),
                    tf.position,
                    player.eye_height(),
                    player.game_mode,
                    if y_rot.is_finite() { y_rot } else { tf.yaw },
                    if x_rot.is_finite() { x_rot } else { tf.pitch },
                    super::systems::cooldown::is_item_on_cooldown(player, &stack),
                )
            })
        else {
            return;
        };
        let is_survival = game_mode == GameMode::Survival;
        if stack.is_empty() {
            return;
        }
        if on_cooldown {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    crate::protocol::packets::encode_block_changed_ack(sequence),
                ),
            );
            return;
        }
        let name = crate::core::GameRegistries::global()
            .items
            .get_key_by_id(stack.item_id)
            .map(ToString::to_string)
            .unwrap_or_default();

        if name == "minecraft:warped_fungus_on_a_stick" {
            self.boost_strider(entity_id, slot, is_survival);
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    crate::protocol::packets::encode_block_changed_ack(sequence),
                ),
            );
            return;
        }
        if name == "minecraft:ender_eye" {
            if dim == crate::world::DIM_OVERWORLD {
                let reach = if is_survival { 4.5 } else { 5.0 };
                let direction = crate::entity::launch_velocity(yaw, pitch, 1.0);
                let eye_y = pos.y + eye_height;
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
                    if is_survival && let Some(player) = self.entities.player_mut(entity_id) {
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

        if let Some(bucket) = super::world_sim::Bucket::from_item(&name, &stack) {
            if matches!(game_mode, GameMode::Survival | GameMode::Creative) {
                let eye = crate::core::Vec3::new(pos.x, pos.y + eye_height, pos.z);
                let direction = crate::entity::launch_velocity(yaw, pitch, 1.);
                if let Some(result) = self
                    .use_bucket(entity_id, &dim, bucket, eye, direction, is_survival)
                    .await
                {
                    self.replace_bucket_item(entity_id, slot, is_survival, result);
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

        if name == "minecraft:fishing_rod" {
            self.handle_fishing_rod_use(entity_id, slot);
            return;
        }
        let Some((player, living)) = self
            .entities
            .query_one_mut::<(&mut PlayerState, &LivingStats)>(entity_id)
        else {
            return;
        };
        if player
            .inventory
            .equip_from_hand(slot, game_mode == GameMode::Creative)
        {
            self.sync_inventory(entity_id);
            self.broadcast_player_equipment(entity_id);
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_BLOCK_CHANGED_ACK,
                    crate::protocol::packets::encode_block_changed_ack(sequence),
                ),
            );
            return;
        }
        // Loaded crossbow fires immediately on right-click and clears charged state.
        if name == "minecraft:crossbow"
            && stack
                .components()
                .custom_data
                .as_ref()
                .and_then(|c| c.get_byte("charged"))
                .is_some_and(|b| b != 0)
        {
            let mut updated = stack.clone();
            if let Some(c) = updated.components_mut().custom_data.as_mut() {
                c.insert("charged", crate::nbt::NbtTag::Byte(0));
            }
            player.inventory.set(slot, updated);
            self.sync_inventory(entity_id);
            if let Some(id) = self.spawn_projectile(
                Some(entity_id),
                crate::entity::ProjectileKind::Arrow,
                3.15,
                2.0,
                None,
            ) && let Some(arrow) = self
                .entities
                .query_one_mut::<&mut crate::entity::ProjectileData>(id)
            {
                arrow.arrow = crate::entity::projectile::ArrowEffects::from_weapon(&stack, true);
            }
            return;
        }
        if name == "minecraft:firework_rocket" && player.fall_flying {
            use rand::Rng;
            let flight = stack.components().fireworks.as_ref().map_or(1, |data| {
                data.get_byte("flight_duration").unwrap_or(0) as u8
            });
            let mut rng = rand::thread_rng();
            // FireworkRocketEntity expires when ++life > lifetime.
            player
                .glide_rockets
                .push(10 * (1 + u16::from(flight)) + rng.gen_range(0..6) + rng.gen_range(0..7) + 1);
            if matches!(player.game_mode, GameMode::Survival | GameMode::Adventure) {
                let mut new_stack = stack.clone();
                new_stack.split(1);
                player.inventory.set(slot, new_stack);
            }
            self.sync_inventory(entity_id);
            return;
        }
        let props = crate::core::GameplayTables::global().item_props(stack.item_id);
        let throwable = match name.as_str() {
            "minecraft:snowball" => Some(crate::entity::ProjectileKind::Snowball),
            "minecraft:egg" => Some(crate::entity::ProjectileKind::Egg),
            "minecraft:ender_pearl" => Some(crate::entity::ProjectileKind::EnderPearl),
            "minecraft:wind_charge" => Some(crate::entity::ProjectileKind::WindCharge),
            "minecraft:splash_potion" => Some(crate::entity::ProjectileKind::SplashPotion),
            _ => None,
        };
        if let Some(kind) = throwable {
            let potion = stack.components().potion_id.clone();
            let survival = player.game_mode == crate::entity::GameMode::Survival;
            player.ticks_since_last_attack = 0;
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
            self.add_item_use_cooldown(entity_id, &stack);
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
        if !usable
            || !super::systems::item_use::can_consume(living, player.game_mode, &props, &name)
        {
            return;
        }
        self.begin_item_use(
            entity_id,
            crate::entity::UsingItem {
                hand,
                slot,
                item_id: stack.item_id,
                ticks: 0,
            },
        );
    }

    pub(super) fn fire_bow_arrow(&mut self, entity_id: EntityId, charge: f32, hand: i32) {
        let charge = charge.clamp(0.0, 1.0);
        let Some((bow_slot, bow_stack, is_survival)) = self.with_player(entity_id, |player| {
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
        }) else {
            return;
        };
        let power_lvl =
            crate::entity::mining::enchantment_level(&bow_stack, "minecraft:power").unwrap_or(0);
        let infinity = crate::entity::mining::enchantment_level(&bow_stack, "minecraft:infinity")
            .is_some_and(|l| l > 0);
        if is_survival {
            let arrow_id = crate::core::GameRegistries::global().item_id("minecraft:arrow");
            if let Some(aid) = arrow_id
                && let Some(player) = self.entities.player_mut(entity_id)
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
        let damage = 2.0 * power_mult;
        if let Some(id) = self.spawn_projectile(
            Some(entity_id),
            crate::entity::ProjectileKind::Arrow,
            speed,
            damage,
            None,
        ) && let Some(arrow) = self
            .entities
            .query_one_mut::<&mut crate::entity::ProjectileData>(id)
        {
            arrow.arrow =
                crate::entity::projectile::ArrowEffects::from_weapon(&bow_stack, charge >= 1.);
        }
    }

    /// A submerged sprint starts swimming. Continued surface contact keeps it
    /// active. Under a low ceiling the short pose can outlast the swim flag.
    fn update_swimming(&mut self, updates: &mut Vec<EntityId>) {
        use crate::entity::physics::{CollisionContext, body_fluid, eyes_in_water, is_water};
        use crate::protocol::entity_data::{POSE_CROUCHING, POSE_SWIMMING};
        let mut caches = super::world_sim::DimChunkCache::new(&self.dimensions, &self.chunks);
        for (ident, tf, col, p, living) in self.entities.query_mut::<(
            &EntityIdentity,
            &Transform,
            &mut crate::entity::Collider,
            &mut PlayerState,
            &LivingStats,
        )>() {
            let pos = tf.position;
            let before = (p.swimming, p.pose());
            let cache = caches.for_dim(&ident.dimension);
            let independent = p.game_mode != GameMode::Spectator
                && p.riding_vehicle_id.is_none()
                && p.sleeping_pos.is_none()
                && !living.dead;
            p.swimming = independent
                && p.sprinting
                && !p.flying
                && !p.fall_flying
                && if p.swimming {
                    body_fluid(col.bounding_box(pos), |bp| cache.get_block(bp)).water()
                } else {
                    let eye_y = pos.y + p.eye_height();
                    let eye = crate::core::Vec3::new(pos.x, eye_y, pos.z).block_pos();
                    is_water(cache.get_block(pos.block_pos()))
                        && eyes_in_water(eye_y, eye, cache.get_block(eye), || {
                            cache.get_block(eye.offset(0, 1, 0))
                        })
                };
            p.restricted_pose = None;
            let desired = p.body_height();
            if independent && desired > col.height {
                let rise = crate::core::Vec3::new(0., desired - col.height, 0.);
                let hit = CollisionContext::player(p, living.fall_distance).resolve(
                    col.bounding_box(pos),
                    rise,
                    0.,
                    false,
                    |bp| cache.get_block(bp),
                );
                if hit.vertical_collision {
                    p.restricted_pose = Some(if col.height + hit.delta.y >= 1.5 - 1e-7 {
                        POSE_CROUCHING
                    } else {
                        POSE_SWIMMING
                    });
                }
            }
            col.height = p.body_height();
            if before != (p.swimming, p.pose()) && !updates.contains(&ident.id) {
                updates.push(ident.id);
            }
        }
    }

    /// `ServerPlayer.checkMovementStatistics` plus `Player.jumpFromGround`. Movement
    /// accepted since the previous tick is charged once here, so packet frequency
    /// cannot change the drain rate.
    fn tick_movement_exhaustion(&mut self) {
        use crate::entity::hunger;
        use crate::entity::physics::{body_fluid, contact, eyes_in_water, is_water};
        let mut caches = super::world_sim::DimChunkCache::new(&self.dimensions, &self.chunks);
        for (ident, tf, col, p, living) in self.entities.query_mut::<(
            &EntityIdentity,
            &Transform,
            &crate::entity::Collider,
            &mut PlayerState,
            &mut LivingStats,
        )>() {
            let delta = std::mem::take(&mut p.move_delta);
            let jump = std::mem::replace(&mut p.jump_exhaustion, 0.0);
            // `Player.causeFoodExhaustion` skips players with invulnerable abilities.
            if !matches!(p.game_mode, GameMode::Survival | GameMode::Adventure) {
                continue;
            }
            let mut exhaustion = jump;
            let moved = delta.x != 0.0 || delta.y != 0.0 || delta.z != 0.0;
            if moved && p.riding_vehicle_id.is_none() {
                let cache = caches.for_dim(&ident.dimension);
                let pos = tf.position;
                // Vanilla rounds travelled distance to centimetres before charging.
                let centimetres = |squared: f64| ((squared.sqrt() as f32) * 100.0).round();
                let distance =
                    centimetres(delta.x * delta.x + delta.y * delta.y + delta.z * delta.z);
                let horizontal = centimetres(delta.x * delta.x + delta.z * delta.z);
                let eye_y = pos.y + p.eye_height();
                let eye = crate::core::Vec3::new(pos.x, eye_y, pos.z).block_pos();
                let eye_in_water = is_water(cache.get_block(eye))
                    && eyes_in_water(eye_y, eye, cache.get_block(eye), || {
                        cache.get_block(eye.offset(0, 1, 0))
                    });
                if p.swimming || eye_in_water {
                    exhaustion += hunger::EXHAUSTION_SWIM * distance * 0.01;
                } else if body_fluid(col.bounding_box(pos), |bp| cache.get_block(bp)).water() {
                    exhaustion += hunger::EXHAUSTION_SWIM * horizontal * 0.01;
                } else if contact::climbable(cache.get_block(pos.block_pos())) {
                    // Climbing and walking/crouching carry no exhaustion.
                } else if tf.on_ground && p.sprinting {
                    exhaustion += hunger::EXHAUSTION_SPRINT * horizontal * 0.01;
                }
            }
            if exhaustion > 0.0 {
                hunger::add_exhaustion(living, exhaustion);
            }
        }
    }

    /// Attached rockets accelerate toward the current look direction every tick.
    /// The rider's client still supplies positions through validated movement packets.
    pub(super) fn tick_glide_rockets(&mut self) {
        for (ident, tf, player, vel, living) in self.entities.query_mut::<(
            &EntityIdentity,
            &Transform,
            &mut PlayerState,
            &mut Velocity,
            &LivingStats,
        )>() {
            if !player.fall_flying
                || player.flying
                || living.dead
                || player.riding_vehicle_id.is_some()
            {
                player.glide_rockets.clear();
                player.glide_step = None;
                continue;
            }
            if player.glide_rockets.is_empty() {
                continue;
            }
            let look = crate::entity::launch_velocity(tf.yaw, tf.pitch, 1.);
            for life in &mut player.glide_rockets {
                vel.x = vel.x * 0.5 + look.x * 0.85;
                vel.y = vel.y * 0.5 + look.y * 0.85;
                vel.z = vel.z * 0.5 + look.z * 0.85;
                *life -= 1;
            }
            player.glide_rockets.retain(|life| *life > 0);
            self.net.send_to(
                ident.id,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_ENTITY_MOTION,
                    crate::protocol::packets::encode_set_entity_motion(ident.id, vel.0),
                ),
            );
        }
    }

    /// A velocity update alone is not a collision. Verify the client-reported
    /// contact at its accepted position, without integrating another flight step.
    pub(super) fn check_glide_impact(
        &mut self,
        id: EntityId,
        from: crate::core::Vec3,
        to: crate::core::Vec3,
        reported: bool,
    ) {
        use crate::entity::physics::CollisionContext;
        let Some((ident, col, player, velocity)) = self.entities.query_one_mut::<(
            &EntityIdentity,
            &crate::entity::Collider,
            &mut PlayerState,
            &mut Velocity,
        )>(id) else {
            return;
        };
        let previous = player.glide_step.take();
        if !player.fall_flying || player.riding_vehicle_id.is_some() || player.flying {
            return;
        }
        let current = Vec3::new(to.x - from.x, 0., to.z - from.z);
        player.glide_step = Some((self.current_tick, current));
        if !reported {
            return;
        }
        let Some((tick, step)) = previous else {
            return;
        };
        if self.current_tick.saturating_sub(tick) > 1 {
            return;
        }
        let speed = step.x.hypot(step.z);
        if speed <= 0.3 {
            return;
        }
        let mut caches = super::world_sim::DimChunkCache::new(&self.dimensions, &self.chunks);
        let cache = caches.for_dim(&ident.dimension);
        let probe = Vec3::new(step.x.clamp(-1e-5, 1e-5), 0., step.z.clamp(-1e-5, 1e-5));
        let hit = CollisionContext::player(player, 0.).resolve(
            col.bounding_box(to),
            probe,
            0.,
            false,
            |p| cache.get_block(p),
        );
        // Keep the measured tangential motion. A reported collision alone
        // cannot convert voluntary deceleration into wall damage.
        let mut remaining = current;
        let mut blocked = false;
        if (hit.delta.x - probe.x).abs() > 1e-9 && current.x * step.x >= 0. {
            blocked = true;
            remaining.x = 0.;
            velocity.x = 0.;
        }
        if (hit.delta.z - probe.z).abs() > 1e-9 && current.z * step.z >= 0. {
            blocked = true;
            remaining.z = 0.;
            velocity.z = 0.;
        }
        if !blocked {
            return;
        }
        let damage = ((speed - remaining.x.hypot(remaining.z)) * 10. - 3.) as f32;
        if damage > 0. {
            player.glide_step = None;
            self.hurt(id, None, crate::api::DamageKind::FlyIntoWall, damage);
        }
    }

    fn teleport_chorus_fruit(&mut self, entity_id: EntityId) {
        let Some((dim, pos, yaw, pitch, min_y, max_y)) = self
            .entities
            .query_one::<(&EntityIdentity, &Transform)>(entity_id)
            .get()
            .ok()
            .map(|(ident, tf)| {
                let dim = ident.dimension.clone();
                let (min_y, max_y) = self
                    .dimensions
                    .get(&dim)
                    .map(|d| {
                        (
                            d.dimension_type.min_y,
                            d.dimension_type.min_y + d.dimension_type.height,
                        )
                    })
                    .unwrap_or((-64, 320));
                (dim, tf.position, tf.yaw, tf.pitch, min_y, max_y)
            })
        else {
            return;
        };
        let light = crate::world::BlockLightTable::global();
        let regs = crate::core::GameRegistries::global();
        let base_y = pos.y.floor() as i32;
        let top_y = (base_y + 8).clamp(min_y, max_y.saturating_sub(1));
        let bottom_y = (base_y - 8).max(min_y);
        for _ in 0..16 {
            let x = pos.x + (rand::random::<f64>() - 0.5) * 16.0;
            let z = pos.z + (rand::random::<f64>() - 0.5) * 16.0;
            let mut found = None;
            for y in (bottom_y..=top_y).rev() {
                let feet = crate::core::Vec3::new(x, y as f64, z).block_pos();
                let below = self.get_world_block_sync(&dim, feet.offset(0, -1, 0));
                let at = self.get_world_block_sync(&dim, feet);
                let head = self.get_world_block_sync(&dim, feet.offset(0, 1, 0));
                if light.has_collision(below)
                    && !light.has_collision(at)
                    && !light.has_collision(head)
                    && !regs.is_fluid_state(below)
                    && !regs.is_fluid_state(at)
                    && !regs.is_fluid_state(head)
                {
                    found = Some(y as f64);
                    break;
                }
            }
            let Some(y) = found else {
                continue;
            };
            let dest = crate::core::Vec3::new(x, y, z);
            self.cancel_player_actions(entity_id);
            self.handle_player_move(entity_id, dest, None, None, false);
            self.send_player_position(entity_id, dest, yaw, pitch);
            if let Some(living) = self.entities.living_mut(entity_id) {
                living.fall_distance = 0.0;
            }
            if let Some(sound_id) = crate::core::GameplayTables::global()
                .sound_event_id("minecraft:item.chorus_fruit.teleport")
            {
                self.broadcast_within_range_in_dimension(
                    &dim,
                    dest,
                    -1,
                    16.0 * 16.0,
                    OutboundPacket::new(
                        ids::PLAY_CB_SOUND,
                        crate::protocol::packets::encode_sound(sound_id, 0, dest, 1.0, 1.0, 0),
                    ),
                );
            }
            return;
        }
    }

    pub(super) fn tick_player_survival(&mut self) {
        use super::systems::survival::{SurvivalEffects, advance};
        let SurvivalEffects {
            health_packets,
            expired_effects,
            mut pose_updates,
            starve_ids,
            ended_use,
            completed_use,
            used_items,
            expired_item_cooldowns,
            potion_uses,
            periodic_effects,
            elytra_damage_ids,
            sleeping_ids,
            overworld_players,
            overworld_sleeping_ready,
            players,
        } = advance(
            &mut self.entities,
            self.level_data.difficulty,
            self.current_tick,
        );
        self.update_swimming(&mut pose_updates);
        self.tick_movement_exhaustion();
        self.profile.count(super::TickPhase::Survival, players);

        // Structural changes are safe once the survival query has ended.
        for id in ended_use {
            self.take_item_use(id);
        }
        for (id, group) in expired_item_cooldowns {
            if let Ok(identifier) = crate::core::Identifier::parse(&group) {
                self.send_to(
                    id,
                    OutboundPacket::new(
                        ids::PLAY_CB_COOLDOWN,
                        crate::protocol::packets::encode_cooldown(&identifier, 0),
                    ),
                );
            }
        }
        for (id, stack) in used_items {
            if let Some(player) = self.entities.player_mut(id) {
                player.ticks_since_last_attack = 0;
            }
            let name = crate::core::GameRegistries::global()
                .items
                .get_key_by_id(stack.item_id)
                .map(ToString::to_string)
                .unwrap_or_default();
            if name == "minecraft:chorus_fruit" {
                self.teleport_chorus_fruit(id);
            }
            self.add_item_use_cooldown(id, &stack);
        }
        let mut wither_targets = Vec::new();
        for (id, name, amplifier) in periodic_effects {
            match name.as_str() {
                "minecraft:regeneration" => {
                    let (health, food, sat) = {
                        let Some(living) = self.entities.living_mut(id) else {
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
                        let Some(living) = self.entities.living_mut(id) else {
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
                    let exhausts = self.entities.player(id).is_some_and(|p| {
                        matches!(p.game_mode, GameMode::Survival | GameMode::Adventure)
                    });
                    if exhausts && let Some(living) = self.entities.living_mut(id) {
                        crate::entity::hunger::add_exhaustion(
                            living,
                            crate::entity::hunger::EXHAUSTION_HUNGER_EFFECT
                                * (amplifier + 1) as f32,
                        );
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
            let dim = self.entity_dimension(id).to_owned();
            let pkt = OutboundPacket::new(
                ids::PLAY_CB_REMOVE_MOB_EFFECT,
                crate::protocol::packets::encode_remove_mob_effect(id, effect_id),
            );
            self.broadcast_to_observers(&dim, id, true, pkt);
        }
        for (id, potion) in potion_uses {
            self.apply_potion_effects_for_use(id, potion);
        }
        for (id, _slot, slot_pkt) in completed_use {
            let dim = self.entity_dimension(id).to_owned();
            self.send_to(
                id,
                OutboundPacket::new(ids::PLAY_CB_CONTAINER_SET_SLOT, slot_pkt),
            );
            self.broadcast_to_observers(
                &dim,
                id,
                true,
                OutboundPacket::new(
                    ids::PLAY_CB_ENTITY_EVENT,
                    crate::protocol::packets::encode_entity_event(id, 9),
                ),
            );
            if let Some(sound_id) =
                crate::core::GameplayTables::global().sound_event_id("minecraft:entity.player.burp")
            {
                let pos = self.player_pos(id);
                self.broadcast_within_range_in_dimension(
                    &dim,
                    pos,
                    -1,
                    16.0 * 16.0,
                    OutboundPacket::new(
                        ids::PLAY_CB_SOUND,
                        crate::protocol::packets::encode_sound(sound_id, 0, pos, 0.5, 1.0, 0),
                    ),
                );
            }
            self.broadcast_player_equipment(id);
        }
        for id in starve_ids {
            self.hurt(id, None, crate::api::DamageKind::Starve, 1.0);
        }
        for id in pose_updates {
            if let Some(entries) = self.player_pose_entries(id) {
                let dim = self.entity_dimension(id).to_owned();
                let body = crate::protocol::entity_data::encode_set_entity_data(id, &entries)
                    .unwrap_or_default();
                self.broadcast_to_observers(
                    &dim,
                    id,
                    true,
                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                );
            }
        }
        for id in elytra_damage_ids {
            self.damage_inventory_slot(id, Some(6), 1);
            let broken_or_low = !self
                .with_player(id, |p| p.has_usable_elytra())
                .unwrap_or(false);
            if broken_or_low {
                if let Some(p) = self.entities.player_mut(id) {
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
            self.cat_morning_gifts(&sleeping_ids);
            for sid in sleeping_ids {
                if let Some(p) = self.entities.player_mut(sid) {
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

    pub(in crate::server::level) fn in_interaction_range(
        &self,
        entity_id: EntityId,
        target_id: EntityId,
    ) -> bool {
        if self.entities.dimension(entity_id) != self.entities.dimension(target_id) {
            return false;
        }
        // Match Paper's eye-to-AABB interaction range, including the default
        // three-block client allowance. Scripted mounts do not use this path.
        let Some((eye, range)) = self
            .entities
            .query_one::<(&Transform, &PlayerState, &LivingStats)>(entity_id)
            .get()
            .ok()
            .and_then(|(tf, p, living)| {
                if living.dead || p.game_mode == GameMode::Spectator {
                    return None;
                }
                let mut eye = tf.position;
                eye.y += p.eye_height();
                Some((
                    eye,
                    if p.game_mode == GameMode::Creative {
                        8.
                    } else {
                        6.
                    },
                ))
            })
        else {
            return false;
        };

        let Some(bounds) = self
            .entities
            .collider(target_id)
            .zip(self.entities.position(target_id))
            .map(|(c, pos)| c.bounding_box(pos))
        else {
            return false;
        };
        let closest = crate::core::Vec3::new(
            eye.x.clamp(bounds.min_x, bounds.max_x),
            eye.y.clamp(bounds.min_y, bounds.max_y),
            eye.z.clamp(bounds.min_z, bounds.max_z),
        );
        eye.distance_squared(closest) < range * range
    }

    // Return false to let shared lead and animal feeding handlers consume the interaction.
    fn interact_equine(
        &mut self,
        player: EntityId,
        id: EntityId,
        kind: crate::entity::MobKind,
        hand: i32,
        held: Option<(usize, u32)>,
    ) -> bool {
        use crate::entity::{
            ai::{SKELETON_HORSE, ZOMBIE_HORSE},
            components::EquineState,
        };
        if !matches!(hand, 0 | 1) || !self.can_act(player) || !self.in_interaction_range(player, id)
        {
            return true;
        }
        let item = held
            .and_then(|(_, i)| crate::core::GameRegistries::global().items.get_key_by_id(i))
            .map(ToString::to_string);
        let name = item.as_deref().unwrap_or_default();
        if name == "minecraft:lead" {
            return false;
        }
        let llama = kind.is_llama();
        let Some((tamed, saddled)) = self
            .entities
            .get_comp::<EquineState>(id)
            .map(|h| (h.tamed, h.saddle.is_some()))
        else {
            return true;
        };
        if kind == SKELETON_HORSE && !tamed {
            return true;
        }
        let food = match name {
            "minecraft:red_mushroom" if kind == ZOMBIE_HORSE => Some((3., 0, 3, false)),
            _ if matches!(kind, ZOMBIE_HORSE | SKELETON_HORSE) => None,
            "minecraft:wheat" if llama => Some((2., 10, 3, false)),
            "minecraft:hay_block" if llama => Some((10., 90, 6, true)),
            _ if llama => None,
            "minecraft:wheat" => Some((2., 20, 3, false)),
            "minecraft:sugar" => Some((1., 30, 3, false)),
            "minecraft:hay_block" => Some((20., 180, 0, false)),
            "minecraft:apple" | "minecraft:carrot" => Some((3., 60, 3, false)),
            "minecraft:golden_carrot" => Some((4., 60, 5, true)),
            "minecraft:golden_apple" | "minecraft:enchanted_golden_apple" => {
                Some((10., 240, 10, true))
            }
            _ => None,
        };
        if let (Some((heal, seconds, temper, breed)), Some((slot, _))) = (food, held) {
            let mut used = false;
            if let Some((l, a, h)) = self.entities.query_one_mut::<(
                &mut crate::entity::LivingStats,
                &mut Ageable,
                &mut EquineState,
            )>(id)
            {
                if l.health < l.max_health {
                    l.health = (l.health + heal).min(l.max_health);
                    used = true;
                }
                if seconds > 0 && a.age_ticks < 0 && !a.age_locked {
                    a.age_ticks = (a.age_ticks + seconds * 20).min(0);
                    a.is_baby = a.age_ticks < 0;
                    used = true;
                } else if breed && tamed && a.age_ticks == 0 && a.love_ticks == 0 {
                    a.love_ticks = 600;
                    used = true;
                }
                let max = if llama { 30 } else { 100 };
                if temper > 0 && (used || !tamed) && h.temper < max {
                    h.temper = (h.temper + temper).min(max);
                    used = true;
                }
            }
            if used {
                self.consume_held_item(player, slot);
            }
            return true;
        }
        if self.mob_is_baby(id) != Some(false) {
            return true;
        }
        if tamed
            && (llama || matches!(kind, crate::entity::ai::DONKEY | crate::entity::ai::MULE))
            && name == "minecraft:chest"
            && let Some((slot, _)) = held
            && let Some(h) = self.entities.query_one_mut::<&mut EquineState>(id)
            && !h.chest
        {
            h.chest = true;
            self.consume_held_item(player, slot);
            if let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
                id,
                &[(19, EntityDataValue::Boolean(true))],
            ) {
                self.broadcast_to_observers(
                    &self.entity_dimension(id),
                    id,
                    false,
                    OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                );
            }
            return true;
        }
        if kind == crate::entity::ai::TRADER_LLAMA
            && self
                .entities
                .get_comp::<Leashable>(id)
                .and_then(|l| l.leashed_to)
                .and_then(|holder| self.mob_kind(holder))
                .is_some_and(|m| m.entity_type_name() == "minecraft:wandering_trader")
        {
            return true;
        }
        if !llama
            && tamed
            && !saddled
            && name == "minecraft:saddle"
            && let Some((slot, _)) = held
        {
            let mut stack = self
                .with_player(player, |p| p.inventory.get(slot).clone())
                .unwrap();
            stack.count = 1;
            if let Some(h) = self.entities.query_one_mut::<&mut EquineState>(id) {
                h.saddle = Some(stack.clone());
                self.consume_held_item(player, slot);
                self.broadcast_to_observers(
                    &self.entity_dimension(id),
                    id,
                    false,
                    OutboundPacket::new(
                        ids::PLAY_CB_SET_EQUIPMENT,
                        crate::protocol::entity_data::encode_set_equipment(id, &[(7, stack)]),
                    ),
                );
            }
        } else if (tamed || held.is_none())
            && self.with_player(player, |p| !p.sneaking) == Some(true)
        {
            self.mount_entity(player, id);
        }
        true
    }

    fn interact_pet(
        &mut self,
        player: EntityId,
        pet: EntityId,
        hand: i32,
        held: Option<(usize, u32)>,
    ) -> bool {
        if !matches!(hand, 0 | 1)
            || !self.can_act(player)
            || !self.in_interaction_range(player, pet)
            || held.is_some_and(|(slot, _)| {
                self.with_player(player, |p| {
                    super::systems::cooldown::is_item_on_cooldown(p, p.inventory.get(slot))
                }) != Some(false)
            })
        {
            return true;
        }
        let Some(uuid) = self.entities.uuid(player) else {
            return true;
        };
        let Some(kind) = self.mob_kind(pet) else {
            return true;
        };
        let wolf = kind == crate::entity::MobKind::Wolf;
        let owner = self.mob_owner_uuid(pet).flatten();
        let name = held
            .and_then(|(_, item)| {
                crate::core::GameRegistries::global()
                    .items
                    .get_key_by_id(item)
            })
            .map(|key| key.to_string());
        let bird = kind == crate::entity::ai::PARROT;
        if bird
            && name.as_deref() == Some("minecraft:cookie")
            && let Some((slot, _)) = held
        {
            self.consume_held_item(player, slot);
            self.hurt(pet, Some(player), crate::api::DamageKind::Melee, f32::MAX);
            return true;
        }
        let food = name
            .as_deref()
            .is_some_and(|n| kind.tempt_item_names().contains(&n));
        if let Some((slot, item)) = held {
            let taming_item = if bird {
                name.as_deref().is_some_and(|n| {
                    crate::core::TagRegistry::global().has_tag("item", "minecraft:parrot_food", n)
                })
            } else if wolf {
                name.as_deref() == Some("minecraft:bone")
            } else {
                food
            };
            if wolf
                && (taming_item || name.as_deref() == Some("minecraft:lead"))
                && self
                    .entities
                    .get_comp::<crate::entity::MobCombatTarget>(pet)
                    .is_some_and(|c| c.anger_end_time > self.current_tick)
            {
                return true;
            }
            if owner.is_none() && taming_item {
                self.consume_held_item(player, slot);
                let success = self
                    .target_random
                    .get_or_insert_with(|| {
                        crate::world::noise::LegacyRandomSource::new(self.level_data.seed)
                    })
                    .next_u32_bounded(if bird { 10 } else { 3 })
                    == 0;
                if !wolf
                    && !bird
                    && let Some(core) = self.entities.query_one_mut::<&mut MobCore>(pet)
                {
                    core.persistence_required = true;
                }
                if success {
                    self.set_mob_owner_uuid(pet, Some(uuid));
                    if !bird && let Some(tame) = self.entities.query_one_mut::<&mut Tameable>(pet) {
                        tame.sitting = true;
                    }
                }
                self.broadcast_to_observers(
                    &self.entity_dimension(pet),
                    pet,
                    false,
                    OutboundPacket::new(
                        ids::PLAY_CB_ENTITY_EVENT,
                        crate::protocol::packets::encode_entity_event(
                            pet,
                            if success { 7 } else { 6 },
                        ),
                    ),
                );
                return true;
            }
            if food && owner.is_some() {
                if (wolf || owner == Some(uuid))
                    && let Some(living) = self.entities.living_mut(pet)
                    && living.health < living.max_health
                {
                    let nutrition = crate::core::GameplayTables::global().item_nutrition(item);
                    living.health = (living.health
                        + f32::from(nutrition) * if wolf { 2. } else { 1. })
                    .min(living.max_health);
                    self.consume_held_item(player, slot);
                    return true;
                }
                if let Some(age) = self.entities.query_one_mut::<&mut Ageable>(pet) {
                    if age.age_ticks < 0 {
                        if !age.age_locked {
                            age.age_ticks += age.age_ticks.saturating_neg() / 200 * 20;
                            self.consume_held_item(player, slot);
                        }
                        return true;
                    }
                    if age.age_ticks == 0 && age.love_ticks == 0 {
                        return false;
                    }
                }
            }
        }
        if name.as_deref() == Some("minecraft:lead") {
            return false;
        }
        if owner == Some(uuid)
            && (!bird || self.entity_transform(pet).is_some_and(|tf| tf.on_ground))
            && let Some(tame) = self.entities.query_one_mut::<&mut Tameable>(pet)
        {
            tame.sitting = !tame.sitting;
            if wolf
                && let Some(combat) = self
                    .entities
                    .query_one_mut::<&mut crate::entity::MobCombatTarget>(pet)
            {
                combat.target_entity = None;
                combat.target_selector = Default::default();
            }
        }
        true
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
        if self.entities.kind(target_id) == Some(EntityKind::Vehicle) {
            if self.in_interaction_range(entity_id, target_id) {
                self.mount_vehicle(entity_id, target_id);
            }
            return;
        }

        // 0b. Right-clicking a Villager opens MerchantMenu trading GUI.
        if self.mob_kind(target_id) == Some(MobKind::Villager) {
            self.open_villager_merchant(entity_id, target_id).await;
            return;
        }

        let held_info = self
            .with_player(entity_id, |p| {
                let slot = if hand == 1 {
                    OFFHAND_SLOT
                } else {
                    p.inventory.selected_slot_index()
                };
                let stack = p.inventory.get(slot);
                (!stack.is_empty()).then_some((slot, stack.item_id))
            })
            .flatten();
        if self.mob_kind(target_id) == Some(crate::entity::ai::COPPER_GOLEM)
            && matches!(hand, 0 | 1)
            && self.can_act(entity_id)
            && self.in_interaction_range(entity_id, target_id)
            && self.interact_copper(entity_id, target_id, held_info)
        {
            return;
        }
        if self.mob_kind(target_id) == Some(crate::entity::ai::ALLAY)
            && matches!(hand, 0 | 1)
            && self.can_act(entity_id)
            && self.in_interaction_range(entity_id, target_id)
        {
            self.interact_allay(entity_id, target_id, hand, held_info);
            return;
        }
        if let Some(kind) = self.mob_kind(target_id)
            && kind.is_nautilus()
        {
            if !matches!(hand, 0 | 1)
                || !self.can_act(entity_id)
                || !self.in_interaction_range(entity_id, target_id)
            {
                return;
            }
            self.interact_nautilus(entity_id, target_id, kind, held_info);
            return;
        }
        if self
            .mob_kind(target_id)
            .is_some_and(crate::entity::components::mob_has_tameable)
            && self.interact_pet(entity_id, target_id, hand, held_info)
        {
            return;
        }
        if self.mob_kind(target_id) == Some(crate::entity::ai::HAPPY_GHAST)
            && self.interact_happy_ghast(entity_id, target_id, hand, held_info)
        {
            return;
        }
        if let Some(k) = self.mob_kind(target_id)
            && k.is_camel()
            && self.interact_camel(entity_id, target_id, k, hand, held_info)
        {
            return;
        }
        if let Some(k) = self.mob_kind(target_id)
            && k.is_equine()
            && self.interact_equine(entity_id, target_id, k, hand, held_info)
        {
            return;
        }
        if self.mob_kind(target_id) == Some(crate::entity::ai::STRIDER) {
            if !matches!(hand, 0 | 1)
                || !self.can_act(entity_id)
                || !self.in_interaction_range(entity_id, target_id)
            {
                return;
            }
            let item = held_info
                .and_then(|(_, id)| GameRegistries::global().items.get_key_by_id(id))
                .map(ToString::to_string);
            let adult = self.mob_is_baby(target_id) == Some(false);
            if !adult
                && item.as_deref() == Some("minecraft:warped_fungus")
                && let Some((slot, _)) = held_info
                && let Some(age) = self.entities.query_one_mut::<&mut Ageable>(target_id)
                && !age.age_locked
                && age.age_ticks < 0
            {
                age.age_ticks += age.age_ticks.saturating_neg() / 200 * 20;
                self.consume_held_item(entity_id, slot);
                return;
            }
            let saddled = self
                .entities
                .get_comp::<crate::entity::components::StriderState>(target_id)
                .is_some_and(|s| s.saddle.is_some());
            if adult
                && !saddled
                && item.as_deref() == Some("minecraft:saddle")
                && let Some((slot, _)) = held_info
            {
                let mut stack = self
                    .with_player(entity_id, |p| p.inventory.get(slot).clone())
                    .unwrap();
                stack.count = 1;
                if let Some(state) = self
                    .entities
                    .query_one_mut::<&mut crate::entity::components::StriderState>(target_id)
                {
                    state.saddle = Some(stack.clone());
                    self.consume_held_item(entity_id, slot);
                    self.broadcast_to_observers(
                        &self.entity_dimension(target_id),
                        target_id,
                        false,
                        OutboundPacket::new(
                            ids::PLAY_CB_SET_EQUIPMENT,
                            crate::protocol::entity_data::encode_set_equipment(
                                target_id,
                                &[(7, stack)],
                            ),
                        ),
                    );
                }
                return;
            }
            if adult
                && saddled
                && !matches!(
                    item.as_deref(),
                    Some("minecraft:warped_fungus" | "minecraft:lead")
                )
                && self.with_player(entity_id, |p| !p.sneaking) == Some(true)
            {
                self.mount_entity(entity_id, target_id);
                return;
            }
        }
        let Some((held_slot, item_id)) = held_info else {
            return;
        };
        let regs = GameRegistries::global();
        let Some(item_ident) = regs.items.get_key_by_id(item_id) else {
            return;
        };
        let item_name_owned = item_ident.to_string();
        let item_name = item_name_owned.as_str();
        let Some((
            target_dim,
            target_pos,
            mob_kind,
            is_baby,
            sheared,
            age_info,
            sulfur_state,
            target_health,
            target_collider_height,
        )) = self
            .entities
            .query_one::<(
                &EntityIdentity,
                &Transform,
                &MobCore,
                Option<&Ageable>,
                Option<&SheepState>,
                Option<&crate::entity::components::SulfurCubeState>,
                Option<&crate::entity::LivingStats>,
                Option<&crate::entity::Collider>,
            )>(target_id)
            .get()
            .ok()
            .map(|(ident, tf, core, age, sheep, sulfur, living, col)| {
                (
                    ident.dimension.clone(),
                    tf.position,
                    core.mob_kind,
                    age.is_some_and(|a| a.is_baby),
                    sheep.is_some_and(|s| s.sheared),
                    age.map(|a| (a.age_ticks, a.age_locked, a.is_baby)),
                    sulfur.cloned(),
                    living.map(|l| (l.dead, l.health, l.max_health)),
                    col.map(|c| c.height).unwrap_or(0.49),
                )
            })
        else {
            return;
        };

        if mob_kind == crate::entity::ai::ARMADILLO {
            if item_name == "minecraft:brush" && !is_baby {
                if self.can_act(entity_id)
                    && self.in_interaction_range(entity_id, target_id)
                    && matches!(hand, 0 | 1)
                {
                    self.drop_armadillo_scute(&target_dim, target_pos);
                    if self.with_player(entity_id, |p| p.game_mode) != Some(GameMode::Creative) {
                        self.damage_inventory_slot(entity_id, Some(held_slot), 16);
                    }
                }
                return;
            }
            if self.armadillo_curled(target_id) {
                return;
            }
        }
        if mob_kind == MobKind::Creeper
            && crate::core::TagRegistry::global()
                .has_item_tag("minecraft:creeper_igniters", item_name)
        {
            if !matches!(hand, 0 | 1)
                || !self.can_act(entity_id)
                || !self.in_interaction_range(entity_id, target_id)
                || self.with_player(entity_id, |p| {
                    super::systems::cooldown::is_item_on_cooldown(p, p.inventory.get(held_slot))
                }) != Some(false)
            {
                return;
            }
            if let Some(c) = self
                .entities
                .query_one_mut::<&mut crate::entity::CreeperState>(target_id)
            {
                c.ignited = true;
                if let Ok(body) = encode_set_entity_data(
                    target_id,
                    &[(
                        crate::protocol::entity_data::DATA_CREEPER_IS_IGNITED,
                        EntityDataValue::Boolean(true),
                    )],
                ) {
                    self.broadcast_to_observers(
                        &target_dim,
                        target_id,
                        false,
                        OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                    );
                }
                let charge = item_name == "minecraft:fire_charge";
                self.creeper_sound(
                    &target_dim,
                    target_pos,
                    if charge {
                        "minecraft:item.firecharge.use"
                    } else {
                        "minecraft:item.flintandsteel.use"
                    },
                    1.,
                );
                if charge {
                    self.consume_held_item(entity_id, held_slot);
                } else if self.with_player(entity_id, |p| p.game_mode) != Some(GameMode::Creative) {
                    self.damage_inventory_slot(entity_id, Some(held_slot), 1);
                }
            }
            return;
        }

        if mob_kind.entity_type_name() == "minecraft:tadpole"
            && crate::core::TagRegistry::global().has_item_tag("minecraft:frog_food", item_name)
        {
            if !matches!(hand, 0 | 1)
                || !self.can_act(entity_id)
                || !self.in_interaction_range(entity_id, target_id)
                || self.with_player(entity_id, |p| {
                    super::systems::cooldown::is_item_on_cooldown(p, p.inventory.get(held_slot))
                }) != Some(false)
            {
                return;
            }
            if let Some(fish) = self
                .entities
                .query_one_mut::<&mut crate::entity::aquatic::AquaticMob>(target_id)
                && !fish.age_locked
            {
                // AgeableMob truncates to whole seconds before applying the 10% boost.
                let remaining = (24000 - fish.tadpole_ticks).max(0);
                fish.tadpole_ticks += (remaining / 20 / 10) * 20;
                self.consume_held_item(entity_id, held_slot);
            }
            return;
        }

        if mob_kind.is_sulfur_cube() {
            let Some(sulfur) = sulfur_state else {
                return;
            };
            if !matches!(hand, 0 | 1) {
                return;
            }
            let Some(held_stack) = self
                .with_player(entity_id, |p| p.inventory.get(held_slot).clone())
                .filter(|s| !s.is_empty())
            else {
                return;
            };
            let (dead, health, _max_health) = target_health.unwrap_or((false, 0.0, 0.0));
            let alive = !dead && health > 0.0;
            if !self.can_act(entity_id) || !self.in_interaction_range(entity_id, target_id) {
                return;
            }
            let (age_ticks, age_locked, _) = age_info.unwrap_or((0, false, is_baby));
            if is_baby {
                if crate::entity::components::SulfurCubeState::is_food(&held_stack)
                    && !age_locked
                    && age_ticks < 0
                {
                    let ticks_until_adult = -age_ticks;
                    let seconds = ((ticks_until_adult / 20) as f32 * 0.1_f32) as i32;
                    let new_age = (age_ticks + seconds * 20).min(0);
                    let grew = new_age >= 0;
                    if let Some(age) = self.entities.query_one_mut::<&mut Ageable>(target_id) {
                        age.age_ticks = new_age;
                        if grew {
                            age.is_baby = false;
                        }
                    }
                    if grew {
                        self.set_mob_cube_size(target_id, 2, true);
                    }
                    self.consume_held_item(entity_id, held_slot);
                    self.sulfur_sound(
                        &target_dim,
                        target_pos,
                        "minecraft:entity.sulfur_cube.small_eat",
                        1.0,
                        1.0,
                    );
                    return;
                }
                return;
            }
            if sulfur.is_primed() {
                return;
            }
            let igniter = matches!(
                item_name,
                "minecraft:flint_and_steel" | "minecraft:fire_charge"
            );
            if !sulfur.can_explode() || !igniter {
                if item_name == "minecraft:shears" && sulfur.has_body_item() {
                    if let Some(body) = Some(sulfur.body_item.clone()).filter(|s| !s.is_empty()) {
                        self.set_mob_sulfur_body_item(target_id, ItemStack::empty());
                        let drop_pos = Vec3::new(
                            target_pos.x,
                            target_pos.y + target_collider_height * 0.5,
                            target_pos.z,
                        );
                        self.spawn_item_entity_in(&target_dim, body, drop_pos, 10);
                        if let Some(st) = self
                            .entities
                            .query_one_mut::<&mut crate::entity::components::SulfurCubeState>(
                            target_id,
                        ) {
                            st.pickup_timer = 100;
                        }
                        self.sulfur_sound(
                            &target_dim,
                            target_pos,
                            "minecraft:entity.sulfur_cube.eject",
                            1.0,
                            1.0,
                        );
                        if self.with_player(entity_id, |p| p.game_mode) != Some(GameMode::Creative)
                        {
                            self.damage_inventory_slot(entity_id, Some(held_slot), 1);
                        }
                        return;
                    }
                } else if crate::entity::components::SulfurCubeState::is_swallowable(&held_stack) {
                    let same = !sulfur.body_item.is_empty()
                        && sulfur.body_item.item_id == held_stack.item_id;
                    if same {
                        return;
                    }
                    if sulfur.has_body_item() {
                        let drop_pos = Vec3::new(
                            target_pos.x,
                            target_pos.y + target_collider_height * 0.5,
                            target_pos.z,
                        );
                        self.spawn_item_entity_in(
                            &target_dim,
                            sulfur.body_item.clone(),
                            drop_pos,
                            10,
                        );
                    }
                    let mut equipped = held_stack.clone();
                    equipped.count = 1;
                    self.set_mob_sulfur_body_item(target_id, equipped);
                    self.consume_held_item(entity_id, held_slot);
                    self.sulfur_sound(
                        &target_dim,
                        target_pos,
                        "minecraft:entity.sulfur_cube.absorb",
                        1.0,
                        1.0,
                    );
                    return;
                } else if item_name == "minecraft:bucket" && alive {
                    let Some(mut bucket) = ItemStack::from_name("minecraft:sulfur_cube_bucket", 1)
                    else {
                        return;
                    };
                    let mut data = crate::nbt::NbtCompound::new();
                    data.insert("Health", crate::nbt::NbtTag::Float(health));
                    data.insert("age", crate::nbt::NbtTag::Int(age_ticks));
                    data.insert("age_locked", crate::nbt::NbtTag::Byte(i8::from(age_locked)));
                    data.insert("fuse", crate::nbt::NbtTag::Int(sulfur.fuse));
                    data.insert("pickup_timer", crate::nbt::NbtTag::Int(sulfur.pickup_timer));
                    let size = self.mob_cube_size(target_id).unwrap_or(2);
                    data.insert("Size", crate::nbt::NbtTag::Int(i32::from(size) - 1));
                    if self
                        .entities
                        .get_comp::<MobCore>(target_id)
                        .is_some_and(|c| c.persistence_required)
                    {
                        data.insert("PersistenceRequired", crate::nbt::NbtTag::Byte(1));
                    }
                    bucket.components_mut().bucket_entity_data = Some(Box::new(data));
                    if !sulfur.body_item.is_empty() {
                        bucket.components_mut().sulfur_cube_content =
                            Some(Box::new(sulfur.body_item.clone()));
                    }
                    let consume = self
                        .with_player(entity_id, |p| p.game_mode != GameMode::Creative)
                        .unwrap_or(true);
                    self.sulfur_sound(
                        &target_dim,
                        target_pos,
                        "minecraft:item.bucket.fill_sulfur_cube",
                        1.0,
                        1.0,
                    );
                    self.entities.despawn(target_id);
                    self.untrack_and_notify_removed(&target_dim, &[target_id]);
                    self.exchange_bucket(entity_id, held_slot, bucket, consume);
                    return;
                }
                return;
            } else if !self.level_data.tnt_explodes {
                return;
            } else {
                if self.prime_sulfur_cube(target_id, false) {
                    if item_name == "minecraft:flint_and_steel" {
                        if self.with_player(entity_id, |p| p.game_mode) != Some(GameMode::Creative)
                        {
                            self.damage_inventory_slot(entity_id, Some(held_slot), 1);
                        }
                    } else {
                        self.consume_held_item(entity_id, held_slot);
                    }
                }
                return;
            }
        }

        if item_name == "minecraft:water_bucket"
            && let Some(bucket_name) = mob_kind.water_bucket_item()
        {
            if !matches!(hand, 0 | 1)
                || !self.can_act(entity_id)
                || !self.in_interaction_range(entity_id, target_id)
            {
                return;
            }
            let Some(consume) = self
                .with_player(entity_id, |p| {
                    (!super::systems::cooldown::is_item_on_cooldown(p, p.inventory.get(held_slot)))
                        .then_some(p.game_mode != GameMode::Creative)
                })
                .flatten()
            else {
                return;
            };
            let Some(living) = self
                .entities
                .living(target_id)
                .filter(|l| !l.dead && l.health > 0.)
            else {
                return;
            };
            let Some(mut bucket) = ItemStack::from_name(bucket_name, 1) else {
                return;
            };
            let mut data = crate::nbt::NbtCompound::new();
            data.insert("Health", crate::nbt::NbtTag::Float(living.health));
            if let Some(fish) = self
                .entities
                .get_comp::<crate::entity::aquatic::AquaticMob>(target_id)
            {
                let age = self.entities.get_comp::<crate::entity::Ageable>(target_id);
                fish.capture(mob_kind, age.as_deref(), &mut bucket, &mut data);
            }
            bucket.components_mut().bucket_entity_data = Some(Box::new(data));
            let leashed = self
                .entities
                .get_comp::<Leashable>(target_id)
                .is_some_and(|l| l.leashed_to.is_some());
            if self.entities.despawn(target_id) {
                self.untrack_and_notify_removed(&target_dim, &[target_id]);
                if leashed && let Some(lead) = ItemStack::from_name("minecraft:lead", 1) {
                    self.spawn_item_entity_in(&target_dim, lead, target_pos, 10);
                }
                self.exchange_bucket(entity_id, held_slot, bucket, consume);
            }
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

        if mob_kind == crate::entity::ai::OCELOT && mob_kind.tempt_item_names().contains(&item_name)
        {
            if !matches!(hand, 0 | 1)
                || !self.can_act(entity_id)
                || !self.in_interaction_range(entity_id, target_id)
                || self.with_player(entity_id, |p| {
                    super::systems::cooldown::is_item_on_cooldown(p, p.inventory.get(held_slot))
                }) != Some(false)
            {
                return;
            }
            // A trusting ocelot is still a wild animal. No owner or sitting command is assigned.
            if self.mob_is_goal_running(target_id, crate::entity::ai::MobGoal::TemptFood)
                && self
                    .entity_position(entity_id)
                    .is_some_and(|p| p.distance_squared(target_pos) < 9.)
                && let Some(cat) = self
                    .entities
                    .query_one_mut::<&mut crate::entity::components::FelineState>(target_id)
                && !cat.trusting
            {
                let success = self
                    .target_random
                    .get_or_insert_with(|| {
                        crate::world::noise::LegacyRandomSource::new(self.level_data.seed)
                    })
                    .next_u32_bounded(3)
                    == 0;
                cat.trusting = success;
                self.consume_held_item(entity_id, held_slot);
                if success
                    && let Ok(body) = encode_set_entity_data(
                        target_id,
                        &[(
                            crate::protocol::entity_data::DATA_OCELOT_TRUSTING,
                            EntityDataValue::Boolean(true),
                        )],
                    )
                {
                    self.broadcast_to_observers(
                        &target_dim,
                        target_id,
                        false,
                        OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                    );
                }
                self.broadcast_to_observers(
                    &target_dim,
                    target_id,
                    false,
                    OutboundPacket::new(
                        ids::PLAY_CB_ENTITY_EVENT,
                        crate::protocol::packets::encode_entity_event(
                            target_id,
                            if success { 41 } else { 40 },
                        ),
                    ),
                );
                return;
            }
            if is_baby && let Some(age) = self.entities.query_one_mut::<&mut Ageable>(target_id) {
                if !age.age_locked && age.age_ticks < 0 {
                    let seconds = (age.age_ticks.saturating_neg() / 20) / 10;
                    age.age_ticks += seconds * 20;
                    self.consume_held_item(entity_id, held_slot);
                }
                return;
            }
        }

        // 1c. Attaching/detaching Lead on a passive or tameable mob.
        if item_name == "minecraft:lead" {
            let holder_uuid = self.entity_uuid(entity_id);
            let mut consume = false;
            if let Some((core, leash)) = self
                .entities
                .query_one_mut::<(&mut MobCore, &mut Leashable)>(target_id)
            {
                if leash.leashed_to == Some(entity_id) {
                    leash.leashed_to = None;
                    leash.holder_uuid = None;
                } else {
                    leash.leashed_to = Some(entity_id);
                    leash.holder_uuid = holder_uuid;
                    core.persistence_required = true;
                    consume = true;
                }
            } else if let Some(core) = self.entities.query_one_mut::<&mut MobCore>(target_id) {
                core.persistence_required = true;
                self.entities.insert_one(
                    target_id,
                    Leashable {
                        leashed_to: Some(entity_id),
                        holder_uuid,
                    },
                );
                consume = true;
            }
            if consume {
                self.consume_held_item(entity_id, held_slot);
            }
            return;
        }

        // 2. Shearing a sheep -> drops white_wool
        if mob_kind == MobKind::Sheep && !is_baby && !sheared && item_name == "minecraft:shears" {
            if let Some(sheep) = self.entities.query_one_mut::<&mut SheepState>(target_id) {
                sheep.sheared = true;
            }
            self.sync_sheep_wool(&target_dim, target_id, true);
            if let Some(wool_id) = regs.item_id("minecraft:white_wool") {
                self.spawn_item_entity_in(&target_dim, ItemStack::new(wool_id, 2), target_pos, 10);
            }
            return;
        }

        // 2b. Shearing a mooshroom drops five mushrooms and converts it into a cow.
        if mob_kind.entity_type_name() == "minecraft:mooshroom"
            && !is_baby
            && item_name == "minecraft:shears"
        {
            let preserved = self
                .entities
                .get_comp::<MobCore>(target_id)
                .map(|core| (core.no_ai, core.persistence_required));
            self.entities.despawn(target_id);
            self.untrack_and_notify_removed(&target_dim, &[target_id]);
            if let Some(cow) = self.spawn_mob_in(&target_dim, MobKind::Cow, target_pos) {
                if let Some((no_ai, persistent)) = preserved
                    && let Some(mut core) = self.entities.get_comp_mut::<MobCore>(cow)
                {
                    core.no_ai = no_ai;
                    core.persistence_required |= persistent;
                }
            }
            if let Some(mushroom) = regs.item_id("minecraft:red_mushroom") {
                for _ in 0..5 {
                    self.spawn_item_entity_in(
                        &target_dim,
                        ItemStack::new(mushroom, 1),
                        target_pos,
                        10,
                    );
                }
            }
            return;
        }

        // 2c. Shearing a bogged sets sheared metadata and drops two mushrooms.
        if mob_kind == crate::entity::ai::BOGGED
            && item_name == "minecraft:shears"
            && self.can_act(entity_id)
            && self.in_interaction_range(entity_id, target_id)
        {
            let already_sheared = self
                .entities
                .get_comp::<crate::entity::components::BoggedState>(target_id)
                .is_none_or(|b| b.sheared);
            if !already_sheared {
                if let Some(mut bogged) = self
                    .entities
                    .get_comp_mut::<crate::entity::components::BoggedState>(target_id)
                {
                    bogged.sheared = true;
                }
                if let Ok(body) = crate::protocol::entity_data::encode_set_entity_data(
                    target_id,
                    &[(
                        crate::protocol::entity_data::DATA_BOGGED_SHEARED,
                        crate::protocol::entity_data::EntityDataValue::Boolean(true),
                    )],
                ) {
                    self.broadcast_to_observers(
                        &target_dim,
                        target_id,
                        false,
                        OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
                    );
                }
                // Paper `shearing/bogged`: 2 rolls choosing equally between brown & red mushroom.
                for i in 0..2_u64 {
                    let pick = ((self.current_tick ^ (target_id as u64) ^ i) & 1) == 0;
                    let drop_name = if pick {
                        "minecraft:brown_mushroom"
                    } else {
                        "minecraft:red_mushroom"
                    };
                    if let Some(mushroom) = regs.item_id(drop_name) {
                        self.spawn_item_entity_in(
                            &target_dim,
                            ItemStack::new(mushroom, 1),
                            crate::core::Vec3::new(target_pos.x, target_pos.y + 1.99, target_pos.z),
                            10,
                        );
                    }
                }
                return;
            }
        }

        // 2d. Curing a weak ZombieVillager with a Golden Apple (Paper `ZombieVillager.mobInteract`).
        if mob_kind == MobKind::ZombieVillager
            && item_name == "minecraft:golden_apple"
            && self.can_act(entity_id)
            && self.in_interaction_range(entity_id, target_id)
        {
            if self.has_effect(target_id, "minecraft:weakness") {
                self.consume_held_item(entity_id, held_slot);
                let starter = self.entity_uuid(entity_id);
                let mut rng = crate::world::noise::LegacyRandomSource::new(
                    (self.current_tick as i64)
                        .wrapping_mul(341873128712)
                        .wrapping_add(i64::from(target_id)),
                );
                let time = rng.next_u32_bounded(2401) as i32 + 3600;
                self.start_zombie_villager_curing(target_id, starter, time, true);
            }
            return;
        }

        if mob_kind == crate::entity::ai::PANDADATA && item_name == "minecraft:bamboo" {
            if !matches!(hand, 0 | 1)
                || !self.can_act(entity_id)
                || !self.in_interaction_range(entity_id, target_id)
            {
                return;
            }
            if is_baby {
                return;
            }
            let (age_ticks, love_ticks) = age_info
                .map(|(a, _, _)| {
                    (
                        a,
                        self.entities
                            .get_comp::<Ageable>(target_id)
                            .map_or(0, |x| x.love_ticks),
                    )
                })
                .unwrap_or((0, 0));
            if age_ticks == 0 && love_ticks == 0 {
                self.consume_held_item(entity_id, held_slot);
                if let Some((core, age)) = self
                    .entities
                    .query_one_mut::<(&mut MobCore, &mut Ageable)>(target_id)
                {
                    age.love_ticks = 600;
                    core.persistence_required = true;
                }
                return;
            }
            let can_sit = self
                .entities
                .get_comp::<crate::entity::components::PandaState>(target_id)
                .is_some_and(|p| {
                    !p.is_sitting()
                        && p.unhappy_counter <= 0
                        && super::panda_ai::can_perform_action(&p, self.level_data.thundering)
                });
            if !can_sit {
                return;
            }
            let state = self.get_world_block_sync(&target_dim, target_pos.block_pos());
            if GameRegistries::global()
                .block_name_static_from_state(state)
                .is_some_and(|n| n == "minecraft:water")
            {
                return;
            }
            self.consume_held_item(entity_id, held_slot);
            if let Some(bamboo) = ItemStack::from_name("minecraft:bamboo", 1) {
                self.set_mob_main_hand(target_id, bamboo);
            }
            if let Some(panda) = self
                .entities
                .query_one_mut::<&mut crate::entity::components::PandaState>(target_id)
            {
                panda.set_flag(crate::entity::components::PANDA_FLAG_SIT, true);
                panda.eat_counter = 1;
            }
            return;
        }

        if mob_kind == crate::entity::ai::DOLPHIN
            && crate::core::TagRegistry::global().has_item_tag("minecraft:fishes", item_name)
        {
            if !matches!(hand, 0 | 1)
                || !self.can_act(entity_id)
                || !self.in_interaction_range(entity_id, target_id)
            {
                return;
            }
            if is_baby
                && let Some(age) = self.entities.query_one_mut::<&mut Ageable>(target_id)
                && !age.age_locked
                && age.age_ticks < 0
            {
                age.age_ticks += age.age_ticks.saturating_neg() / 200 * 20;
            } else if let Some(d) = self
                .entities
                .query_one_mut::<&mut crate::entity::aquatic::DolphinState>(target_id)
            {
                d.fed = true;
                self.marine_sync(
                    target_id,
                    (
                        17,
                        crate::protocol::entity_data::EntityDataValue::Boolean(true),
                    ),
                );
            }
            self.marine_sound(target_id, "minecraft:entity.dolphin.eat");
            self.consume_held_item(entity_id, held_slot);
            return;
        }

        // 3. Feeding / breeding passive animals (marks persistent + spawns baby if partner in love)
        let axolotl_food = mob_kind.entity_type_name() == "minecraft:axolotl"
            && item_name == "minecraft:tropical_fish_bucket";
        let bee_food = mob_kind == crate::entity::ai::BEE
            && crate::core::TagRegistry::global().has_item_tag("minecraft:bee_food", item_name);
        if bee_food
            || (matches!(mob_kind, crate::entity::ai::FOX | crate::entity::ai::TURTLE)
                && mob_kind.tempt_item_names().contains(&item_name))
        {
            if !matches!(hand, 0 | 1)
                || !self.can_act(entity_id)
                || !self.in_interaction_range(entity_id, target_id)
            {
                return;
            }
            if is_baby
                && let Some(age) = self.entities.query_one_mut::<&mut Ageable>(target_id)
                && !age.age_locked
                && age.age_ticks < 0
            {
                age.age_ticks += age.age_ticks.saturating_neg() / 200 * 20;
                self.consume_held_item(entity_id, held_slot);
                return;
            }
        }
        if !is_baby
            && (bee_food || axolotl_food || mob_kind.tempt_item_names().contains(&item_name))
        {
            if self
                .entities
                .get_comp::<crate::entity::aquatic::TurtleState>(target_id)
                .is_some_and(|t| t.egg)
            {
                return;
            }
            let breed_goal = matches!(
                mob_kind,
                crate::entity::ai::AXOLOTL
                    | crate::entity::ai::SNIFFER
                    | crate::entity::ai::GOAT
                    | crate::entity::ai::ARMADILLO
                    | crate::entity::ai::FROG
                    | crate::entity::ai::TURTLE
                    | MobKind::Cow
                    | crate::entity::ai::MOOSHROOM
                    | crate::entity::ai::FOX
                    | crate::entity::ai::BEE
                    | crate::entity::ai::STRIDER
                    | crate::entity::ai::OCELOT
                    | MobKind::Cat
                    | MobKind::Wolf
                    | MobKind::Sheep
                    | MobKind::Pig
                    | MobKind::Chicken
            );
            if breed_goal
                && (!self.can_act(entity_id)
                    || !self.in_interaction_range(entity_id, target_id)
                    || !self
                        .entities
                        .get_comp::<Ageable>(target_id)
                        .is_some_and(|age| age.age_ticks == 0 && age.love_ticks == 0))
            {
                return;
            }
            if axolotl_food {
                if !matches!(hand, 0 | 1)
                    || !self.can_act(entity_id)
                    || !self.in_interaction_range(entity_id, target_id)
                    || !self
                        .entities
                        .get_comp::<Ageable>(target_id)
                        .is_some_and(|age| age.age_ticks == 0 && age.love_ticks == 0)
                    || self.with_player(entity_id, |p| {
                        super::systems::cooldown::is_item_on_cooldown(p, p.inventory.get(held_slot))
                    }) != Some(false)
                {
                    return;
                }
                let survival = self.with_player(entity_id, |p| p.game_mode != GameMode::Creative)
                    == Some(true);
                self.replace_bucket_item(entity_id, held_slot, survival, "minecraft:water_bucket");
            } else {
                self.consume_held_item(entity_id, held_slot);
            }
            if let Some((core, age)) = self
                .entities
                .query_one_mut::<(&mut MobCore, &mut Ageable)>(target_id)
            {
                age.love_ticks = 600;
                core.persistence_required = true;
            }
            if mob_kind == crate::entity::ai::FOX {
                let uuid = self.entity_uuid(entity_id);
                if let Some(fox) = self
                    .entities
                    .query_one_mut::<&mut crate::entity::components::FoxState>(target_id)
                {
                    fox.love_cause = uuid;
                }
            }
            if breed_goal {
                // BreedGoal or AnimalMakeLove chooses a partner and completes courtship.
                return;
            }
            // Check for another nearby adult of same kind in love
            let partner_id = self
                .entities
                .query::<(&EntityIdentity, &Transform, &MobCore, &Ageable)>()
                .iter()
                .find(|(ident, tf, core, age)| {
                    ident.id != target_id
                        && ident.dimension == target_dim
                        && tf.position.distance_squared(target_pos) <= 64.0
                        && core.mob_kind == mob_kind
                        && !age.is_baby
                        && age.love_ticks > 0
                })
                .map(|(ident, _, _, _)| ident.id);
            if let Some(pid) = partner_id {
                if let Some(age) = self.entities.query_one_mut::<&mut Ageable>(pid) {
                    age.love_ticks = 0;
                }
                if let Some(age) = self.entities.query_one_mut::<&mut Ageable>(target_id) {
                    age.love_ticks = 0;
                }
                self.spawn_baby_mob(&target_dim, mob_kind, target_pos);
                self.spawn_experience_orbs(&target_dim, target_pos, 3);
            }
        }
    }

    fn sulfur_sound(&self, dim: &str, pos: Vec3, name: &str, volume: f32, pitch: f32) {
        if let Some(sound) = crate::core::GameplayTables::global().sound_event_id(name) {
            let body = crate::protocol::packets::encode_sound(sound, 0, pos, volume, pitch, 0);
            self.broadcast_within_range_in_dimension(
                dim,
                pos,
                -1,
                16.0 * 16.0,
                OutboundPacket::new(ids::PLAY_CB_SOUND, body),
            );
        }
    }

    fn interact_nautilus(
        &mut self,
        player: EntityId,
        id: EntityId,
        kind: crate::entity::MobKind,
        held: Option<(usize, u32)>,
    ) {
        use crate::entity::components::NautilusState;
        let adult = self.mob_is_baby(id) == Some(false);
        let tame = self.mob_owner_uuid(id).flatten().is_some();
        if tame && adult && self.with_player(player, |p| p.sneaking) == Some(true) {
            return;
        }
        if let Some((slot, item)) = held
            && let Some(name) = crate::core::GameRegistries::global()
                .items
                .get_key_by_id(item)
        {
            let name = name.to_string();
            let tags = crate::core::TagRegistry::global();
            let taming = adult && !tame;
            if tags.has_item_tag(
                if taming {
                    "minecraft:nautilus_taming_items"
                } else {
                    "minecraft:nautilus_food"
                },
                &name,
            ) {
                if taming {
                    let success = self
                        .target_random
                        .get_or_insert_with(|| {
                            crate::world::noise::LegacyRandomSource::new(self.level_data.seed)
                        })
                        .next_u32_bounded(3)
                        == 0;
                    if success {
                        self.set_mob_owner_uuid(id, self.entity_uuid(player));
                        if let Some(mut core) = self.entities.get_comp_mut::<MobCore>(id) {
                            core.persistence_required = true;
                        }
                        self.marine_sync(
                            id,
                            (
                                crate::protocol::entity_data::DATA_TAME_FLAGS,
                                EntityDataValue::Byte(4),
                            ),
                        );
                    }
                    self.broadcast_to_observers(
                        &self.entity_dimension(id),
                        id,
                        false,
                        OutboundPacket::new(
                            ids::PLAY_CB_ENTITY_EVENT,
                            crate::protocol::packets::encode_entity_event(
                                id,
                                if success { 7 } else { 6 },
                            ),
                        ),
                    );
                } else if let Some(l) = self.entities.living_mut(id)
                    && adult
                    && l.health < l.max_health
                {
                    l.health = (l.health + 2.).min(l.max_health);
                } else if let Some(age) = self.entities.query_one_mut::<&mut Ageable>(id)
                    && !age.age_locked
                    && age.age_ticks < 0
                {
                    age.age_ticks += age.age_ticks.saturating_neg() / 200 * 20;
                } else if kind == crate::entity::ai::NAUTILUS
                    && let Some(age) = self.entities.query_one_mut::<&mut Ageable>(id)
                    && age.age_ticks == 0
                    && age.love_ticks == 0
                {
                    age.love_ticks = 600;
                } else {
                    return;
                }
                if tags.has_item_tag("minecraft:nautilus_bucket_food", &name) {
                    let survival = self.with_player(player, |p| p.game_mode != GameMode::Creative)
                        == Some(true);
                    self.replace_bucket_item(player, slot, survival, "minecraft:water_bucket");
                } else {
                    self.consume_held_item(player, slot);
                }
                return;
            }
            if name == "minecraft:saddle"
                && tame
                && adult
                && let Some(mut stack) = self.with_player(player, |p| p.inventory.get(slot).clone())
                && let Some(n) = self.entities.query_one_mut::<&mut NautilusState>(id)
                && n.saddle.is_none()
            {
                stack.count = 1;
                n.saddle = Some(stack.clone());
                self.consume_held_item(player, slot);
                self.broadcast_to_observers(
                    &self.entity_dimension(id),
                    id,
                    false,
                    OutboundPacket::new(
                        ids::PLAY_CB_SET_EQUIPMENT,
                        encode_set_equipment(id, &[(7, stack)]),
                    ),
                );
                return;
            }
            if name == "minecraft:lead" {
                return;
            }
        }
        if adult && tame {
            self.mount_entity(player, id);
        }
    }

    pub(super) fn consume_held_item(&mut self, entity_id: EntityId, slot: usize) {
        if let Some(player) = self.entities.player_mut(entity_id)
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
        self.cancel_player_actions(entity_id);
        if let Some(player) = self.entities.player_mut(entity_id) {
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
