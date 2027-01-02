//! Paper TransportItemsBetweenContainers. The hand is the only in-transit inventory.
use super::*;
use crate::entity::{
    ItemStack,
    brain::GlobalPos,
    components::{CopperState, Leashable},
};
use crate::world::BlockEntity;
use MemoryModuleType as Mem;
use std::collections::BTreeMap;

type Slots = BTreeMap<u8, ItemStack>;
fn accepts(items: &Slots, hand: &ItemStack) -> bool {
    items.values().all(ItemStack::is_empty) || items.values().any(|s| s.item_id == hand.item_id)
}
fn transfer(items: &mut Slots, hand: &mut ItemStack) {
    if hand.is_empty() {
        if let Some((&slot, s)) = items.iter_mut().find(|(_, s)| !s.is_empty()) {
            *hand = s.split(16);
            if s.is_empty() {
                items.remove(&slot);
            }
        }
    } else if accepts(items, hand) {
        for slot in 0..27 {
            let s = items.entry(slot).or_default();
            if s.is_empty() {
                *s = std::mem::take(hand);
                break;
            }
            if s.can_stack_with(hand) {
                let n = s.max_stack_size().saturating_sub(s.count).min(hand.count);
                s.count += n;
                hand.split(n);
                if hand.is_empty() {
                    break;
                }
            }
        }
    }
}
fn chest(kind: &str, taking: bool) -> bool {
    if taking {
        TagRegistry::global().has_block_tag("minecraft:copper_chests", kind)
    } else {
        matches!(kind, "minecraft:chest" | "minecraft:trapped_chest")
    }
}
fn center(p: BlockPos) -> Vec3 {
    Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5)
}

impl ServerLevel {
    pub(in crate::server::level) fn interact_copper(
        &mut self,
        player: EntityId,
        id: EntityId,
        held: Option<(usize, u32)>,
    ) -> bool {
        let Some((slot, item)) = held else {
            let held_item = self.helper_hand(id);
            if held_item.is_empty() {
                return false;
            }
            let dim = self.entity_dimension(id);
            let Some(pos) = self.entity_position(id) else {
                return false;
            };
            self.set_mob_main_hand(id, ItemStack::empty());
            self.spawn_item_entity_in(&dim, held_item, Vec3::new(pos.x, pos.y + 0.5, pos.z), 10);
            return true;
        };
        let Some(name) = GameRegistries::global().items.get_key_by_id(item) else {
            return false;
        };
        let name = name.to_string();
        let wax = name == "minecraft:honeycomb";
        let Some(mut c) = self.entities.get_comp_mut::<CopperState>(id) else {
            return false;
        };
        if wax && c.next_weather != -2 {
            c.next_weather = -2;
        } else if TagRegistry::global().has_item_tag("minecraft:axes", &name)
            && (c.next_weather == -2 || c.weather > 0)
        {
            if c.next_weather != -2 {
                c.weather -= 1;
            }
            c.next_weather = -1;
            self.marine_sync(id, (16, EntityDataValue::CopperWeather(c.weather as i32)));
        } else {
            return false;
        }
        drop(c);
        if wax {
            self.consume_held_item(player, slot);
        } else if self.with_player(player, |p| p.game_mode) != Some(GameMode::Creative) {
            self.damage_inventory_slot(player, Some(slot), 1);
        }
        self.marine_sound(
            id,
            if wax {
                "minecraft:item.honeycomb.wax_on"
            } else {
                "minecraft:item.axe.scrape"
            },
        );
        true
    }
    pub(in crate::server::level) async fn copper_statue(
        &mut self,
        id: EntityId,
        dim: &str,
        p: BlockPos,
    ) {
        if self.get_world_block_sync(dim, p) != 0
            || self.entity_position(id).is_none_or(|v| v.block_pos() != p)
        {
            return;
        }
        if let Some(state) =
            GameRegistries::global().block_state_id("minecraft:oxidized_copper_golem_statue")
        {
            self.set_world_block_in(dim, p, state).await;
            if self.get_world_block_sync(dim, p) == state {
                self.drop_helper_items(id, dim, center(p));
                self.entities.despawn(id);
                self.untrack_and_notify_removed(dim, &[id]);
            }
        }
    }
}

impl BrainTickContext<'_> {
    fn transport_target(&self, brain: &MobBrain, taking: bool) -> Option<BlockPos> {
        let pos = self.mob_pos();
        let b = pos.block_pos();
        let chunks = self.level.chunks_for_dimension(&self.dim_id);
        let mut candidates = Vec::new();
        for x in ((b.x - 32) >> 4)..=((b.x + 32) >> 4) {
            for z in ((b.z - 32) >> 4)..=((b.z + 32) >> 4) {
                let Some(h) = chunks.get_loaded_sync(crate::core::ChunkPos::new(x, z)) else {
                    continue;
                };
                let chunk = h.read().expect("chunk lock poisoned");
                for (&p, be) in chunk.block_entities() {
                    if !matches!(be, BlockEntity::Chest { .. })
                        || (p.x - b.x).abs() > 32
                        || (p.y - b.y).abs() > 8
                        || (p.z - b.z).abs() > 32
                    {
                        continue;
                    }
                    let state = chunk.get_block((p.x & 15) as usize, p.y, (p.z & 15) as usize);
                    if GameRegistries::global().block_name_static_from_state(state).is_some_and(|s|chest(s,taking))
                        && ![Mem::VisitedBlockPositions,Mem::UnreachableTransportBlockPositions].iter().any(|m|matches!(brain.get_memory(*m),Some(MemoryValue::GlobalPosList(list)) if list.iter().any(|gp|gp.dimension==self.dim_id&&gp.pos==p))){
                        candidates.push(p);
                    }
                }
            }
        }
        candidates.into_iter().min_by(|&a, &b| {
            pos.distance_squared(center(a))
                .total_cmp(&pos.distance_squared(center(b)))
                .then((a.x, a.y, a.z).cmp(&(b.x, b.y, b.z)))
        })
    }
    fn close_copper(&mut self, brain: &mut MobBrain, c: &mut CopperState) {
        if let Some(p) = c.target.take()
            && c.interaction > 0
        {
            self.side_effects
                .copper_chests
                .push((self.dim_id.clone(), p));
        }
        c.interaction = 0;
        c.travelling = 0;
        c.phase = 0;
        brain.erase_memory(Mem::WalkTarget);
        brain.erase_memory(Mem::LookTarget);
        self.stop_navigation();
    }
    fn remember_chest(&self, brain: &mut MobBrain, p: BlockPos, unreachable: bool) {
        let key = if unreachable {
            Mem::UnreachableTransportBlockPositions
        } else {
            Mem::VisitedBlockPositions
        };
        let mut list = match brain.get_memory(key) {
            Some(MemoryValue::GlobalPosList(l)) => l.clone(),
            _ => Vec::new(),
        };
        list.push(GlobalPos::new(&self.dim_id, p));
        if list.len() > if unreachable { 50 } else { 10 } {
            self.transport_pause(brain);
        } else {
            brain.set_memory_with_expiry(key, MemoryValue::GlobalPosList(list), 6000);
        }
    }
    fn transport_pause(&self, brain: &mut MobBrain) {
        brain.set_memory(Mem::TransportItemsCooldownTicks, MemoryValue::Int(140));
        brain.erase_memory(Mem::VisitedBlockPositions);
        brain.erase_memory(Mem::UnreachableTransportBlockPositions);
    }
    fn move_copper_items(&mut self, brain: &mut MobBrain, c: &mut CopperState) {
        let id = self.mob_id;
        let mut hand = self.level.helper_hand(id);
        let taking = hand.is_empty();
        if brain.has_memory_value(Mem::IsPanicking)
            || brain.has_memory_value(Mem::TransportItemsCooldownTicks)
            || self
                .level
                .entities
                .get_comp::<Leashable>(id)
                .is_some_and(|l| l.leashed_to.is_some())
        {
            if c.target.is_some() {
                self.close_copper(brain, c);
            }
            return;
        }
        let Some(p) = c.target.or_else(|| self.transport_target(brain, taking)) else {
            self.transport_pause(brain);
            return;
        };
        c.target = Some(p);
        let Some(h) = self
            .level
            .chunks_for_dimension(&self.dim_id)
            .get_loaded_sync(p.chunk_pos())
        else {
            self.close_copper(brain, c);
            return;
        };
        if !GameRegistries::global()
            .block_name_static_from_state(self.cache.get_block(p))
            .is_some_and(|s| chest(s, taking))
        {
            self.close_copper(brain, c);
            return;
        }
        let above = self.cache.get_block(p.offset(0, 1, 0));
        let lid = crate::core::Aabb::new(
            p.x as f64,
            p.y as f64 + 1.,
            p.z as f64,
            p.x as f64 + 1.,
            p.y as f64 + 2.,
            p.z as f64 + 1.,
        );
        if crate::world::BlockLightTable::global().is_redstone_conductor(above)
            || self
                .level
                .entities
                .query::<(
                    &EntityIdentity,
                    &Transform,
                    &Collider,
                    &crate::entity::components::CatState,
                )>()
                .iter()
                .any(|(ident, tf, col, cat)| {
                    ident.dimension == self.dim_id
                        && cat.flags & 1 != 0
                        && lid.intersects(&col.bounding_box(tf.position))
                })
        {
            self.remember_chest(brain, p, true);
            self.close_copper(brain, c);
            return;
        }
        let dist = self.mob_pos().distance_squared(center(p));
        if dist > 4. || c.interaction == 0 && dist > 2.56 {
            if c.interaction > 0 {
                self.close_copper(brain, c);
                return;
            }
            c.travelling += 1;
            if c.travelling > 200 {
                self.remember_chest(brain, p, true);
                self.close_copper(brain, c);
                return;
            }
            brain.set_memory(
                Mem::WalkTarget,
                MemoryValue::WalkTarget(BrainWalkTarget {
                    target: BrainPositionTarget::Block(p),
                    speed_modifier: 1.,
                    close_enough_dist: 1,
                }),
            );
            brain.set_memory(
                Mem::LookTarget,
                MemoryValue::LookTarget(BrainPositionTarget::Block(p)),
            );
            return;
        }
        let from = self.mob_eye();
        if ![
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ]
        .into_iter()
        .any(|(x, y, z)| {
            let mid = center(p);
            let end = Vec3::new(
                mid.x + x as f64 * 0.501,
                mid.y + y as f64 * 0.501,
                mid.z + z as f64 * 0.501,
            );
            mob_has_line_of_sight_cached(self.cache, from, end)
        }) {
            self.remember_chest(brain, p, true);
            self.close_copper(brain, c);
            return;
        }
        if c.interaction == 0 {
            self.stop_navigation();
            brain.erase_memory(Mem::WalkTarget);
            if self
                .level
                .entities
                .query::<(&EntityIdentity, &CopperState)>()
                .iter()
                .any(|(e, o)| {
                    e.id != id
                        && e.dimension == self.dim_id
                        && o.interaction > 0
                        && o.target == Some(p)
                })
            {
                return;
            }
            let chunk = h.read().expect("chunk lock poisoned");
            let Some(BlockEntity::Chest { items }) = chunk.block_entity(p) else {
                self.close_copper(brain, c);
                return;
            };
            c.phase = if taking {
                if items.values().any(|s| !s.is_empty()) {
                    1
                } else {
                    2
                }
            } else if accepts(items, &hand) {
                3
            } else {
                4
            };
            self.side_effects
                .copper_chests
                .push((self.dim_id.clone(), p));
        }
        c.interaction += 1;
        if c.interaction == 9 {
            let sound = match c.phase {
                1 => "minecraft:entity.copper_golem.item_get",
                2 => "minecraft:entity.copper_golem.item_no_get",
                3 => "minecraft:entity.copper_golem.item_drop",
                _ => "minecraft:entity.copper_golem.item_no_drop",
            };
            self.level.marine_sound(id, sound);
        }
        if c.interaction < 60 {
            return;
        }
        // Re-read contents on the transfer tick. A player or hopper may have
        // changed the chest since it was opened.
        let old = hand.clone();
        if let Some(BlockEntity::Chest { items }) =
            h.write().expect("chunk lock poisoned").block_entity_mut(p)
        {
            transfer(items, &mut hand);
        }
        if old != hand {
            self.level.set_mob_main_hand(id, hand.clone());
        }
        if taking != hand.is_empty() {
            brain.erase_memory(Mem::VisitedBlockPositions);
            brain.erase_memory(Mem::UnreachableTransportBlockPositions);
        } else {
            self.remember_chest(brain, p, false);
        }
        self.close_copper(brain, c);
    }
    pub(super) fn update_copper(&mut self, brain: &mut MobBrain, rng: &mut LegacyRandomSource) {
        let id = self.mob_id;
        let Some(mut c) = self.level.entities.get_comp::<CopperState>(id).map(|s| *s) else {
            return;
        };
        let prev = c.phase;
        let now = self.level.current_tick as i64;
        let mut statue = false;
        if c.next_weather != -2 {
            if c.next_weather == -1 {
                c.next_weather = now + 504000 + i64::from(rng.next_u32_bounded(48001));
            } else if c.weather < 3 && now >= c.next_weather {
                c.weather += 1;
                c.next_weather = if c.weather == 3 {
                    0
                } else {
                    c.next_weather + 504000 + i64::from(rng.next_u32_bounded(48001))
                };
                self.level
                    .marine_sync(id, (16, EntityDataValue::CopperWeather(c.weather as i32)));
            } else if c.weather == 3
                && self.cache.get_block(self.mob_pos().block_pos()) == 0
                && rng.next_f32() <= 0.0058
            {
                statue = true;
                self.close_copper(brain, &mut c);
                self.side_effects.statues.push((
                    id,
                    self.dim_id.clone(),
                    self.mob_pos().block_pos(),
                ));
            }
        }
        if !statue {
            self.move_copper_items(brain, &mut c);
        }
        if prev != c.phase {
            self.level
                .marine_sync(id, (17, EntityDataValue::CopperGolemState(c.phase as i32)));
        }
        if let Some(mut slot) = self.level.entities.get_comp_mut::<CopperState>(id) {
            *slot = c;
        }
    }
}
