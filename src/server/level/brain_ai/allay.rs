use super::*;
use crate::entity::{HandEquipment, ItemStack, brain::GlobalPos, components::AllayState};
use crate::protocol::packets::{encode_take_item_entity, ids};
use crate::server::level::OutboundPacket;
use MemoryModuleType as Mem;

fn center(p: BlockPos) -> Vec3 {
    Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5)
}

impl ServerLevel {
    pub(in crate::server::level) fn helper_hand(&self, id: EntityId) -> ItemStack {
        self.entities
            .get_comp::<HandEquipment>(id)
            .map_or_else(ItemStack::empty, |h| h.main_hand.clone())
    }
    pub(in crate::server::level) fn drop_helper_items(
        &mut self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
    ) {
        let hand = self.helper_hand(id);
        if !hand.is_empty() {
            self.spawn_item_entity_in(dim, hand, pos, 10);
        }
        if let Some(stack) = self
            .entities
            .get_comp::<AllayState>(id)
            .map(|a| a.cargo.clone())
            .filter(|s| !s.is_empty())
        {
            self.spawn_item_entity_in(dim, stack, pos, 10);
        }
    }
    pub(in crate::server::level) fn interact_allay(
        &mut self,
        player: EntityId,
        id: EntityId,
        hand: i32,
        held: Option<(usize, u32)>,
    ) {
        let dim = self.entity_dimension(id);
        let Some(pos) = self.entity_position(id) else {
            return;
        };
        let sample = self.helper_hand(id);
        if let Some((slot, item)) = held {
            if Some(item) == GameRegistries::global().item_id("minecraft:amethyst_shard")
                && self
                    .entities
                    .get_comp::<AllayState>(id)
                    .is_some_and(|a| a.jukebox.is_some() && a.cooldown == 0)
            {
                if let Some(child) = self.spawn_mob_in(&dim, crate::entity::ai::ALLAY, pos) {
                    for mob in [id, child] {
                        if let Some(mut a) = self.entities.get_comp_mut::<AllayState>(mob) {
                            a.cooldown = 6000;
                        }
                        self.marine_sync(mob, (17, EntityDataValue::Boolean(false)));
                    }
                    if let Some(mut c) = self.entities.get_comp_mut::<MobCore>(child) {
                        c.persistence_required = true;
                    }
                    self.consume_held_item(player, slot);
                    self.marine_event(id, 18);
                }
            } else if sample.is_empty()
                && let Some(mut stack) = self.with_player(player, |p| p.inventory.get(slot).clone())
                && let Some(uuid) = self.entity_uuid(player)
            {
                stack.count = 1;
                self.set_mob_main_hand(id, stack);
                self.set_mob_brain_memory(id, Mem::LikedPlayer, MemoryValue::Uuid(uuid));
                self.consume_held_item(player, slot);
                self.marine_sound(id, "minecraft:entity.allay.item_given");
            }
        } else if hand == 0 && !sample.is_empty() {
            self.set_mob_main_hand(id, ItemStack::empty());
            self.erase_mob_brain_memory(id, Mem::LikedPlayer);
            if let Some(stack) = self
                .entities
                .query_one_mut::<&mut AllayState>(id)
                .map(|a| std::mem::take(&mut a.cargo))
                .filter(|s| !s.is_empty())
            {
                self.spawn_item_entity_in(&dim, stack, pos, 10);
            }
            if let Some(rem) = self.with_player_mut(player, |p| p.inventory.add_item(sample))
                && !rem.is_empty()
            {
                self.spawn_item_entity_in(&dim, rem, pos, 10);
            }
            self.sync_inventory(player);
            self.broadcast_player_equipment(player);
            self.marine_sound(id, "minecraft:entity.allay.item_taken");
        }
    }
    pub(in crate::server::level) fn hear_note(&self, dim: &str, pos: BlockPos) {
        let gp = MemoryValue::GlobalPos(GlobalPos::new(dim, pos));
        for (e, t, _, brain) in self
            .entities
            .query::<(&EntityIdentity, &Transform, &AllayState, &mut MobBrain)>()
            .iter()
        {
            if e.dimension == dim
                && t.position.distance_squared(center(pos)) <= 256.
                && brain
                    .get_memory(Mem::LikedNoteblockPosition)
                    .is_none_or(|v| *v == gp)
            {
                brain.set_memory(Mem::LikedNoteblockPosition, gp.clone());
                brain.set_memory(Mem::LikedNoteblockCooldownTicks, MemoryValue::Int(600));
            }
        }
    }
    pub(in crate::server::level) fn allay_music(&self, dim: &str, pos: BlockPos, end: Option<u64>) {
        for (e, t, a) in self
            .entities
            .query::<(&EntityIdentity, &Transform, &mut AllayState)>()
            .iter()
        {
            if e.dimension != dim {
                continue;
            }
            if let Some(end) = end
                && t.position.distance_squared(center(pos)) <= 100.
                && a.jukebox.is_none()
            {
                a.jukebox = Some((pos, end));
                self.marine_sync(e.id, (16, EntityDataValue::Boolean(true)));
            } else if end.is_none() && a.jukebox.is_some_and(|(p, _)| p == pos) {
                a.jukebox = None;
                self.marine_sync(e.id, (16, EntityDataValue::Boolean(false)));
            }
        }
    }
}

fn matches_sample(sample: &ItemStack, stack: &ItemStack) -> bool {
    !sample.is_empty()
        && sample.item_id == stack.item_id
        && sample.components().potion_id == stack.components().potion_id
}

impl BrainTickContext<'_> {
    pub(super) fn sense_allay_item(&mut self, brain: &mut MobBrain) {
        brain.erase_memory(Mem::NearestVisibleWantedItem);
        let sample = self.level.helper_hand(self.mob_id);
        if sample.is_empty()
            || !self.level.level_data.mob_griefing
            || brain.has_memory_value(Mem::ItemPickupCooldownTicks)
        {
            return;
        }
        let pos = self.mob_pos();
        let eye = self.mob_eye();
        let mut best = 256.;
        for (e, t, item) in self
            .level
            .entities
            .query::<(&EntityIdentity, &Transform, &ItemEntityData)>()
            .iter()
        {
            let d = pos.distance_squared(t.position);
            if e.dimension == self.dim_id
                && d <= best
                && item.pickup_delay_ticks == 0
                && matches_sample(&sample, &item.stack)
                && mob_has_line_of_sight_cached(self.cache, eye, t.position)
            {
                best = d;
                brain.set_memory(Mem::NearestVisibleWantedItem, MemoryValue::Entity(e.id));
            }
        }
    }
    fn collect_allay_item(&mut self, brain: &mut MobBrain, a: &mut AllayState) -> Option<Vec3> {
        if !self.level.level_data.mob_griefing
            || brain.has_memory_value(Mem::ItemPickupCooldownTicks)
        {
            return None;
        }
        let Some(MemoryValue::Entity(item)) =
            brain.get_memory(Mem::NearestVisibleWantedItem).cloned()
        else {
            return None;
        };
        let pos = self.level.entity_position(item)?;
        let d = self.mob_pos().distance_squared(pos);
        if d > 1024. || self.level.entity_dimension(item) != self.dim_id {
            return None;
        }
        let sample = self.level.helper_hand(self.mob_id);
        let (taken, remaining) = {
            let mut data = self.level.entities.get_comp_mut::<ItemEntityData>(item)?;
            if data.pickup_delay_ticks > 0 || !matches_sample(&sample, &data.stack) {
                return None;
            }
            if d > 2.25 {
                return Some(pos);
            }
            let n = data.stack.count.min(data.stack.max_stack_size());
            (data.stack.split(n), data.stack.clone())
        };
        a.cargo = taken;
        self.level.broadcast_to_observers(
            &self.dim_id,
            self.mob_id,
            false,
            OutboundPacket::new(
                ids::PLAY_CB_TAKE_ITEM_ENTITY,
                encode_take_item_entity(item, self.mob_id, i32::from(a.cargo.count)),
            ),
        );
        if remaining.is_empty() {
            self.level.entities.despawn(item);
            self.level.untrack_and_notify_removed(&self.dim_id, &[item]);
        } else {
            self.level.marine_sync(
                item,
                (
                    crate::protocol::entity_data::DATA_ITEM,
                    EntityDataValue::ItemStack(remaining),
                ),
            );
        }
        brain.erase_memory(Mem::NearestVisibleWantedItem);
        None
    }
    pub(super) fn update_allay(&mut self, brain: &mut MobBrain, rng: &mut LegacyRandomSource) {
        let id = self.mob_id;
        let Some(mut a) = self
            .level
            .entities
            .get_comp::<AllayState>(id)
            .map(|a| (*a).clone())
        else {
            return;
        };
        let pos = self.mob_pos();
        let panic = brain.has_memory_value(Mem::IsPanicking);
        if a.cooldown > 0 {
            a.cooldown -= 1;
            if a.cooldown == 0 {
                self.level
                    .marine_sync(id, (17, EntityDataValue::Boolean(true)));
            }
        }
        if let Some((p, end)) = a.jukebox
            && (panic
                || self.level.current_tick >= end
                || pos.distance_squared(center(p)) > 100.
                || GameRegistries::global().block_name_static_from_state(self.cache.get_block(p))
                    != Some("minecraft:jukebox"))
        {
            a.jukebox = None;
            self.level
                .marine_sync(id, (16, EntityDataValue::Boolean(false)));
        }
        let note = match brain.get_memory(Mem::LikedNoteblockPosition) {
            Some(MemoryValue::GlobalPos(g))
                if g.dimension == self.dim_id
                    && brain.has_memory_value(Mem::LikedNoteblockCooldownTicks)
                    && pos.distance_squared(center(g.pos)) < 1024. * 1024.
                    && GameRegistries::global()
                        .block_name_static_from_state(self.cache.get_block(g.pos))
                        == Some("minecraft:note_block") =>
            {
                Some(center(g.pos.offset(0, 1, 0)))
            }
            _ => {
                brain.erase_memory(Mem::LikedNoteblockPosition);
                None
            }
        };
        let owner = match brain.get_memory(Mem::LikedPlayer) {
            Some(MemoryValue::Uuid(uuid)) => self
                .level
                .entities
                .id_by_uuid(*uuid)
                .filter(|&p| {
                    self.is_entity_alive_in_dim(p)
                        && self
                            .level
                            .with_player(p, |s| s.game_mode != GameMode::Spectator)
                            == Some(true)
                })
                .and_then(|p| self.level.entity_position(p))
                .filter(|p| p.distance_squared(pos) < 4096.),
            _ => None,
        };
        a.give_ticks = a.give_ticks.saturating_sub(1);
        if !panic {
            let item = if a.cargo.is_empty() {
                self.collect_allay_item(brain, &mut a)
            } else {
                None
            };
            let mut walk = None;
            if let Some(target) = item {
                walk = Some((target, 1.75, 0));
            } else if let Some(target) = note.or(owner) {
                let d = pos.distance_squared(target);
                if !a.cargo.is_empty() && d < 9. {
                    brain.erase_memory(Mem::WalkTarget);
                    self.stop_navigation();
                    if a.give_ticks == 0 {
                        let mut one = a.cargo.clone();
                        one.count = 1;
                        let delta =
                            Vec3::new(target.x - pos.x, target.y + 1. - pos.y, target.z - pos.z);
                        let len = delta.length_squared().sqrt().max(0.001);
                        if self
                            .level
                            .spawn_moving_item(
                                &self.dim_id,
                                one,
                                self.mob_eye(),
                                Vec3::new(
                                    delta.x * 0.2 / len,
                                    delta.y * 0.3 / len,
                                    delta.z * 0.2 / len,
                                ),
                                10,
                            )
                            .is_some()
                        {
                            a.cargo.split(1);
                            a.give_ticks = 20;
                            brain.set_memory(Mem::ItemPickupCooldownTicks, MemoryValue::Int(60));
                            self.level
                                .marine_sound(id, "minecraft:entity.allay.item_thrown");
                        }
                    }
                } else if !a.cargo.is_empty() || d > 256. {
                    walk = Some((target, 2.25, if a.cargo.is_empty() { 4 } else { 1 }));
                }
            } else if !brain.has_memory_value(Mem::WalkTarget)
                && rng.next_u32_bounded(40) == 0
                && let Some(p) = self.find_random_stroll_block(rng, false, pos.block_pos(), 5)
            {
                walk = Some((center(p), 1., 1));
            }
            if let Some((p, speed_modifier, close_enough_dist)) = walk {
                brain.set_memory(
                    Mem::WalkTarget,
                    MemoryValue::WalkTarget(BrainWalkTarget {
                        target: BrainPositionTarget::Pos(p),
                        speed_modifier,
                        close_enough_dist,
                    }),
                );
                brain.set_memory(
                    Mem::LookTarget,
                    MemoryValue::LookTarget(BrainPositionTarget::Pos(p)),
                );
            }
        }
        if let Some(mut slot) = self.level.entities.get_comp_mut::<AllayState>(id) {
            *slot = a;
        }
    }
}
