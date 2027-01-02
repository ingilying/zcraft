//! Paper `AbstractPiglin`, `Piglin`, `PiglinAi`, `PiglinBrute`, `PiglinBruteAi`,
//! `PiglinSpecificSensor`, and `PiglinBruteSpecificSensor`.
use super::*;
use crate::entity::{HandEquipment, ItemStack, ProjectileKind, components::PiglinState};
use crate::protocol::entity_data::{DATA_MOB_FLAGS, EntityDataValue, encode_set_equipment};
use crate::protocol::packets::ids;
use crate::server::level::OutboundPacket;
use MemoryModuleType as Mem;

const BARTER_ENTRIES: &[(&str, u32, u8, u8, Option<&str>)] = &[
    ("minecraft:enchanted_book", 5, 1, 1, None),
    ("minecraft:iron_boots", 8, 1, 1, None),
    (
        "minecraft:potion",
        8,
        1,
        1,
        Some("minecraft:fire_resistance"),
    ),
    (
        "minecraft:splash_potion",
        8,
        1,
        1,
        Some("minecraft:fire_resistance"),
    ),
    ("minecraft:potion", 10, 1, 1, Some("minecraft:water")),
    ("minecraft:iron_nugget", 10, 10, 36, None),
    ("minecraft:ender_pearl", 10, 2, 4, None),
    ("minecraft:dried_ghast", 10, 1, 1, None),
    ("minecraft:string", 20, 3, 9, None),
    ("minecraft:quartz", 20, 5, 12, None),
    ("minecraft:obsidian", 40, 1, 1, None),
    ("minecraft:crying_obsidian", 40, 1, 3, None),
    ("minecraft:fire_charge", 40, 1, 1, None),
    ("minecraft:leather", 40, 2, 4, None),
    ("minecraft:soul_sand", 40, 2, 8, None),
    ("minecraft:nether_brick", 40, 2, 8, None),
    ("minecraft:spectral_arrow", 40, 6, 12, None),
    ("minecraft:gravel", 40, 8, 16, None),
    ("minecraft:blackstone", 40, 8, 16, None),
];

pub(in crate::server::level) fn roll_piglin_barter(rng: &mut LegacyRandomSource) -> ItemStack {
    let total: u32 = BARTER_ENTRIES.iter().map(|e| e.1).sum();
    let mut pick = rng.next_u32_bounded(total);
    for &(name, weight, min_c, max_c, potion) in BARTER_ENTRIES {
        if pick < weight {
            let count = if max_c > min_c {
                min_c + rng.next_u32_bounded(u32::from(max_c - min_c + 1)) as u8
            } else {
                min_c
            };
            let mut reward = ItemStack::from_name(name, count).unwrap_or_default();
            match name {
                "minecraft:enchanted_book" | "minecraft:iron_boots" => {
                    let soul = crate::core::GameplayTables::global()
                        .enchantment_id("minecraft:soul_speed")
                        .expect("registered enchantment") as u16;
                    let level = 1 + rng.next_u32_bounded(3) as u8;
                    let components = reward.components_mut();
                    if name == "minecraft:enchanted_book" {
                        components.stored_enchantments.push((soul, level));
                    } else {
                        components.enchantments.push((soul, level));
                    }
                }
                "minecraft:potion" | "minecraft:splash_potion" => {
                    reward.components_mut().potion_id = potion.map(str::to_owned);
                }
                _ => {}
            }
            return reward;
        }
        pick -= weight;
    }
    ItemStack::from_name("minecraft:obsidian", 1).unwrap_or_default()
}

fn is_zombified_kind(kind: MobKind) -> bool {
    matches!(kind, MobKind::ZombifiedPiglin | crate::entity::ai::ZOGLIN)
}

fn is_nemesis_kind(kind: MobKind) -> bool {
    kind == MobKind::WitherSkeleton || kind.entity_type_name() == "minecraft:wither"
}

pub(super) fn is_loved_item(stack: &ItemStack) -> bool {
    !stack.is_empty()
        && GameRegistries::global()
            .items
            .get_key_by_id(stack.item_id)
            .is_some_and(|n| {
                TagRegistry::global().has_item_tag("minecraft:piglin_loved", &n.to_string())
            })
}

fn is_barter_currency(stack: &ItemStack) -> bool {
    !stack.is_empty()
        && Some(stack.item_id) == GameRegistries::global().item_id("minecraft:gold_ingot")
}

fn is_crossbow(stack: &ItemStack) -> bool {
    !stack.is_empty()
        && Some(stack.item_id) == GameRegistries::global().item_id("minecraft:crossbow")
}

fn is_valid_piglin_repellent(state_id: u32) -> bool {
    let Some(name) = GameRegistries::global().block_name_static_from_state(state_id) else {
        return false;
    };
    if !TagRegistry::global().has_block_tag("minecraft:piglin_repellents", name) {
        return false;
    }
    if name == "minecraft:soul_campfire" {
        return crate::core::BlockStateTable::global()
            .properties(state_id)
            .iter()
            .any(|(k, v)| k == "lit" && v == "true");
    }
    true
}

impl ServerLevel {
    pub(in crate::server::level) fn player_wearing_safe_gold_armor(
        &self,
        player_id: EntityId,
    ) -> bool {
        let regs = GameRegistries::global();
        let tags = TagRegistry::global();
        self.with_player(player_id, |player| {
            [5usize, 6, 7, 8].into_iter().any(|slot| {
                let stack = player.inventory.get(slot);
                !stack.is_empty()
                    && regs.items.get_key_by_id(stack.item_id).is_some_and(|n| {
                        tags.has_item_tag("minecraft:piglin_safe_armor", &n.to_string())
                    })
            })
        })
        .unwrap_or(false)
    }

    fn player_holding_loved_item(&self, player_id: EntityId) -> bool {
        self.with_player(player_id, |player| {
            is_loved_item(player.inventory.held_item())
                || is_loved_item(player.inventory.get(crate::entity::OFFHAND_SLOT))
        })
        .unwrap_or(false)
    }

    pub(in crate::server::level) fn piglin_offhand(&self, id: EntityId) -> ItemStack {
        self.entities
            .get_comp::<HandEquipment>(id)
            .map_or_else(ItemStack::empty, |h| h.off_hand.clone())
    }

    pub(in crate::server::level) fn set_mob_off_hand(&mut self, id: EntityId, stack: ItemStack) {
        let dim = self.entity_dimension(id);
        if let Some(mut hand) = self.entities.get_comp_mut::<HandEquipment>(id) {
            hand.off_hand = stack.clone();
        }
        self.broadcast_to_observers(
            &dim,
            id,
            false,
            OutboundPacket::new(
                ids::PLAY_CB_SET_EQUIPMENT,
                encode_set_equipment(id, &[(1, stack)]),
            ),
        );
    }

    pub(in crate::server::level) fn piglin_is_converting(&self, id: EntityId) -> bool {
        let dim = self.entity_dimension(id);
        if dim == "minecraft:the_nether" {
            return false;
        }
        let no_ai = self
            .entities
            .get_comp::<MobCore>(id)
            .is_none_or(|c| c.no_ai);
        let immune = self
            .entities
            .get_comp::<PiglinState>(id)
            .is_none_or(|p| p.immune_to_zombification);
        !no_ai && !immune
    }

    pub(in crate::server::level) fn tick_abstract_piglin_zombification(
        &mut self,
        id: EntityId,
    ) -> bool {
        let converting = self.piglin_is_converting(id);
        let mut trigger = false;
        if let Some(mut p) = self.entities.get_comp_mut::<PiglinState>(id) {
            if converting {
                p.time_in_overworld += 1;
                if p.time_in_overworld > 300 {
                    trigger = true;
                }
            } else {
                p.time_in_overworld = 0;
            }
        }
        trigger
    }

    pub(in crate::server::level) fn convert_piglin_to_zombified(&mut self, id: EntityId) {
        let dim = self.entity_dimension(id);
        let Some((tf, vel, baby, hand, persistent, aware, kind, inv)) = self
            .entities
            .query_one::<(
                &Transform,
                &crate::server::level::Velocity,
                Option<&Ageable>,
                Option<&HandEquipment>,
                &MobCore,
                &PiglinState,
            )>(id)
            .get()
            .ok()
            .map(|(tf, vel, age, hand, core, ps)| {
                (
                    *tf,
                    *vel,
                    age.is_some_and(|a| a.is_baby),
                    hand.cloned(),
                    core.persistence_required,
                    core.aware,
                    core.mob_kind,
                    ps.inventory.clone(),
                )
            })
        else {
            return;
        };
        let admiring = self.mob_brain_has_memory(id, Mem::AdmiringItem);
        let mut kept_hand = hand.unwrap_or_default();
        if kind == MobKind::Piglin {
            if admiring && !kept_hand.off_hand.is_empty() {
                let drop = std::mem::take(&mut kept_hand.off_hand);
                self.spawn_item_entity_in(&dim, drop, tf.position, 10);
            }
            for stack in inv {
                if !stack.is_empty() {
                    self.spawn_item_entity_in(&dim, stack, tf.position, 10);
                }
            }
        }
        self.entities.despawn(id);
        self.untrack_and_notify_removed(&dim, &[id]);
        let new_id = self.insert_mob(&dim, MobKind::ZombifiedPiglin, tf.position, |builder| {
            builder.add(tf);
            builder.add(vel);
            builder.add(kept_hand);
            if let Some(age) = builder.get_mut::<&mut Ageable>() {
                age.is_baby = baby;
            }
            builder.add(Collider::for_mob(MobKind::ZombifiedPiglin, baby));
            if let Some(core) = builder.get_mut::<&mut MobCore>() {
                core.persistence_required = persistent;
                core.aware = aware;
            }
        });
        self.apply_effect(new_id, "minecraft:nausea", 200, 0);
        let sound = if kind == crate::entity::ai::PIGLIN_BRUTE {
            "minecraft:entity.piglin_brute.converted_to_zombified"
        } else {
            "minecraft:entity.piglin.converted_to_zombified"
        };
        self.creeper_sound(&dim, tf.position, sound, 1.0);
    }

    pub(in crate::server::level) fn drop_piglin_inventory(
        &mut self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
    ) {
        let items = self
            .entities
            .get_comp_mut::<PiglinState>(id)
            .map(|mut p| std::mem::take(&mut p.inventory))
            .unwrap_or_default();
        for stack in items {
            if !stack.is_empty() {
                self.spawn_item_entity_in(dim, stack, pos, 10);
            }
        }
    }

    pub(in crate::server::level) fn interact_piglin(
        &mut self,
        player: EntityId,
        id: EntityId,
        hand: i32,
        held: Option<(usize, u32)>,
    ) -> bool {
        if !matches!(hand, 0 | 1) || !self.can_act(player) || !self.in_interaction_range(player, id)
        {
            return false;
        }
        let Some((slot, item_id)) = held else {
            return false;
        };
        if Some(item_id) != GameRegistries::global().item_id("minecraft:gold_ingot") {
            return false;
        }
        let is_baby = self.mob_is_baby(id).unwrap_or(false);
        let disabled = self.mob_brain_has_memory(id, Mem::AdmiringDisabled);
        let already = self.mob_brain_has_memory(id, Mem::AdmiringItem);
        if is_baby || disabled || already {
            return false;
        }
        let Some(mut stack) = self.with_player(player, |p| p.inventory.get(slot).clone()) else {
            return false;
        };
        stack.count = 1;
        self.consume_held_item(player, slot);
        let prev = self.piglin_offhand(id);
        if !prev.is_empty()
            && let Some(pos) = self.entity_position(id)
        {
            let dim = self.entity_dimension(id);
            self.spawn_item_entity_in(&dim, prev, pos, 10);
        }
        self.set_mob_off_hand(id, stack);
        if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(id) {
            brain.set_memory_with_expiry(Mem::AdmiringItem, MemoryValue::Bool(true), 119);
            brain.erase_memory(Mem::WalkTarget);
        }
        if let Some(mut nav) = self.entities.get_comp_mut::<MobNavigation>(id) {
            nav.stop();
        }
        true
    }

    pub(in crate::server::level) fn anger_nearby_piglins(
        &mut self,
        player_id: EntityId,
        only_if_visible: bool,
    ) {
        let dim = self.entity_dimension(player_id);
        let guard_chests = self
            .dimensions
            .get(&dim)
            .and_then(|d| d.runtime.piglins_guard_chests)
            .unwrap_or(true);
        if !guard_chests {
            return;
        }
        let Some((ppos, gm, puuid)) = self
            .entities
            .query_one::<(&Transform, &PlayerState, &EntityIdentity)>(player_id)
            .get()
            .ok()
            .map(|(tf, p, ident)| (tf.position, p.game_mode, ident.uuid))
        else {
            return;
        };
        if !matches!(gm, GameMode::Survival | GameMode::Adventure) {
            return;
        }
        let target_eye = self.target_eye(player_id, ppos);
        let universal = self.level_data.universal_anger;
        let candidates: Vec<(EntityId, Vec3)> = self
            .entities
            .query::<(
                &EntityIdentity,
                &Transform,
                &MobCore,
                Option<&Ageable>,
                &MobBrain,
            )>()
            .iter()
            .filter_map(|(ident, tf, core, age, brain)| {
                if ident.dimension != dim
                    || core.mob_kind != MobKind::Piglin
                    || core.no_ai
                    || age.is_some_and(|a| a.is_baby)
                    || brain.active_non_core_activity() != Some(Activity::Idle)
                {
                    return None;
                }
                let dx = (tf.position.x - ppos.x).abs();
                let dy = (tf.position.y - ppos.y).abs();
                let dz = (tf.position.z - ppos.z).abs();
                (dx <= 16.5 && dy <= 17.5 && dz <= 16.5).then_some((ident.id, tf.position))
            })
            .collect();
        for (pid, pos) in candidates {
            if only_if_visible {
                let eye = Vec3::new(pos.x, pos.y + 1.79, pos.z);
                let clear = BlockCollisionTable::global()
                    .clear_ray(eye, target_eye, |bp| self.get_world_block_sync(&dim, bp));
                if !clear {
                    continue;
                }
            }
            if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(pid) {
                brain.erase_memory(Mem::CantReachWalkTargetSince);
                brain.set_memory_with_expiry(Mem::AngryAt, MemoryValue::Uuid(puuid), 600);
                if universal {
                    brain.set_memory_with_expiry(Mem::UniversalAnger, MemoryValue::Bool(true), 600);
                }
            }
        }
    }

    fn set_piglin_anger(&mut self, id: EntityId, target_id: EntityId) {
        let Some(uuid) = self.entity_uuid(target_id) else {
            return;
        };
        if !self.valid_mob_attack(id, target_id) {
            return;
        }
        let is_hoglin = self.mob_kind(target_id) == Some(crate::entity::ai::HOGLIN);
        let is_player = self.entities.player(target_id).is_some();
        let can_hunt = self.mob_kind(id) == Some(MobKind::Piglin)
            && self
                .entities
                .get_comp::<PiglinState>(id)
                .is_none_or(|p| !p.cannot_hunt);
        let universal = self.level_data.universal_anger;
        if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(id) {
            brain.erase_memory(Mem::CantReachWalkTargetSince);
            brain.set_memory_with_expiry(Mem::AngryAt, MemoryValue::Uuid(uuid), 600);
            if is_hoglin && can_hunt {
                brain.set_memory_with_expiry(Mem::HuntedRecently, MemoryValue::Bool(true), 1200);
            }
            if is_player && universal {
                brain.set_memory_with_expiry(Mem::UniversalAnger, MemoryValue::Bool(true), 600);
            }
        }
    }

    pub(in crate::server::level) fn piglin_was_hurt_by(
        &mut self,
        victim_id: EntityId,
        attacker_id: EntityId,
    ) {
        let Some(kind) = self.mob_kind(victim_id) else {
            return;
        };
        let attacker_kind = self.mob_kind(attacker_id);
        if kind == crate::entity::ai::PIGLIN_BRUTE {
            if attacker_kind.is_some_and(MobKind::is_abstract_piglin) {
                return;
            }
            self.piglin_maybe_retaliate(victim_id, attacker_id);
            return;
        }
        if kind != MobKind::Piglin || attacker_kind == Some(MobKind::Piglin) {
            return;
        }
        // Cancel admiring without bartering if holding an offhand item.
        let off = self.piglin_offhand(victim_id);
        if !off.is_empty() {
            self.set_mob_off_hand(victim_id, ItemStack::empty());
            if !is_barter_currency(&off)
                && let Some(mut p) = self.entities.get_comp_mut::<PiglinState>(victim_id)
                && p.inventory.len() < 8
            {
                p.inventory.push(off);
            }
        }
        let is_player = self.entities.player(attacker_id).is_some();
        let is_baby = self.mob_is_baby(victim_id).unwrap_or(false);
        let hoglins_outnumber = self
            .entities
            .get_comp::<MobBrain>(victim_id)
            .is_some_and(|b| {
                let p = match b.get_memory(Mem::VisibleAdultPiglinCount) {
                    Some(MemoryValue::Int(n)) => *n + 1,
                    _ => 1,
                };
                let h = match b.get_memory(Mem::VisibleAdultHoglinCount) {
                    Some(MemoryValue::Int(n)) => *n,
                    _ => 0,
                };
                h > p
            });
        if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(victim_id) {
            brain.erase_memory(Mem::CelebrateLocation);
            brain.erase_memory(Mem::Dancing);
            brain.erase_memory(Mem::AdmiringItem);
            if is_player {
                brain.set_memory_with_expiry(Mem::AdmiringDisabled, MemoryValue::Bool(true), 400);
            }
        }
        if is_baby {
            if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(victim_id) {
                brain.set_memory_with_expiry(
                    Mem::AvoidTarget,
                    MemoryValue::Entity(attacker_id),
                    100,
                );
            }
            if self.valid_mob_attack(victim_id, attacker_id) {
                self.piglin_broadcast_anger(victim_id, attacker_id);
            }
        } else if attacker_kind == Some(crate::entity::ai::HOGLIN) && hoglins_outnumber {
            self.piglin_retreat_from(victim_id, attacker_id);
            let peers = self
                .entities
                .get_comp::<MobBrain>(victim_id)
                .and_then(|b| match b.get_memory(Mem::NearestVisibleAdultPiglins) {
                    Some(MemoryValue::EntityList(list)) => Some(list.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            for peer in peers {
                if self.mob_kind(peer) == Some(MobKind::Piglin) {
                    self.piglin_retreat_from(peer, attacker_id);
                }
            }
        } else {
            self.piglin_maybe_retaliate(victim_id, attacker_id);
        }
    }

    fn piglin_retreat_from(&mut self, id: EntityId, target_id: EntityId) {
        if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(id) {
            brain.erase_memory(Mem::AngryAt);
            brain.erase_memory(Mem::AttackTarget);
            brain.erase_memory(Mem::WalkTarget);
            brain.set_memory_with_expiry(Mem::AvoidTarget, MemoryValue::Entity(target_id), 200);
            brain.set_memory_with_expiry(Mem::HuntedRecently, MemoryValue::Bool(true), 1200);
        }
    }

    fn piglin_maybe_retaliate(&mut self, victim_id: EntityId, attacker_id: EntityId) {
        let avoiding = self
            .entities
            .get_comp::<MobBrain>(victim_id)
            .is_some_and(|b| b.active_non_core_activity() == Some(Activity::Avoid));
        if avoiding || !self.valid_mob_attack(victim_id, attacker_id) {
            return;
        }
        self.set_piglin_anger(victim_id, attacker_id);
        self.piglin_broadcast_anger(victim_id, attacker_id);
    }

    fn piglin_broadcast_anger(&mut self, source_id: EntityId, target_id: EntityId) {
        let dim = self.entity_dimension(source_id);
        let Some(pos) = self.entity_position(source_id) else {
            return;
        };
        let mut peers: Vec<EntityId> = self
            .entities
            .get_comp::<MobBrain>(source_id)
            .and_then(|b| match b.get_memory(Mem::NearbyAdultPiglins) {
                Some(MemoryValue::EntityList(list)) => Some(list.clone()),
                _ => None,
            })
            .unwrap_or_default();
        if peers.is_empty() {
            // Fallback before first sensor tick: find nearby adult piglins/brutes within 16 blocks.
            peers = self
                .entities
                .query::<(
                    &EntityIdentity,
                    &Transform,
                    &MobCore,
                    Option<&Ageable>,
                    &LivingStats,
                )>()
                .iter()
                .filter_map(|(ident, tf, core, age, living)| {
                    (ident.id != source_id
                        && ident.dimension == dim
                        && !living.dead
                        && core.mob_kind.is_abstract_piglin()
                        && !age.is_some_and(|a| a.is_baby)
                        && tf.position.distance_squared(pos) <= 256.0)
                        .then_some(ident.id)
                })
                .collect();
        }
        for peer in peers {
            if self.mob_kind(target_id) == Some(crate::entity::ai::HOGLIN)
                && self.mob_kind(peer) != Some(MobKind::Piglin)
            {
                continue;
            }
            self.set_piglin_anger(peer, target_id);
        }
    }

    pub(in crate::server::level) fn finish_piglin_barter(
        &mut self,
        id: EntityId,
        dim: &str,
        target_pos: Vec3,
    ) {
        let stack = self.piglin_offhand(id);
        if stack.is_empty() {
            return;
        }
        self.set_mob_off_hand(id, ItemStack::empty());
        let is_adult = self.mob_is_baby(id) != Some(true);
        let Some(pos) = self.entity_position(id) else {
            return;
        };
        if !is_adult {
            let previous = self.helper_hand(id);
            self.set_mob_main_hand(id, stack);
            if !previous.is_empty() {
                if is_loved_item(&previous) {
                    self.store_piglin_item(id, dim, pos, previous);
                } else {
                    self.spawn_item_entity_in(dim, previous, pos, 10);
                }
            }
        } else if is_barter_currency(&stack) {
            let mut rng = self
                .target_random
                .take()
                .unwrap_or_else(|| LegacyRandomSource::new(self.level_data.seed));
            let reward = roll_piglin_barter(&mut rng);
            self.target_random = Some(rng);
            if !reward.is_empty() {
                let spawn_pos = Vec3::new(pos.x, pos.y + 1.2, pos.z);
                if let Some(item_id) = self.spawn_item_entity_in(dim, reward, spawn_pos, 10) {
                    let dx = target_pos.x - pos.x;
                    let dy = (target_pos.y + 1.0) - (pos.y + 1.2);
                    let dz = target_pos.z - pos.z;
                    let len = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-6);
                    self.entities.set_velocity(
                        item_id,
                        Vec3::new(dx / len * 0.3, (dy / len * 0.3).max(0.1), dz / len * 0.3),
                    );
                }
            }
        } else {
            self.store_piglin_item(id, dim, pos, stack);
        }
    }

    fn store_piglin_item(&mut self, id: EntityId, dim: &str, pos: Vec3, stack: ItemStack) {
        let stored = self
            .entities
            .get_comp_mut::<PiglinState>(id)
            .is_some_and(|mut p| {
                if p.inventory.len() < 8 {
                    p.inventory.push(stack.clone());
                    true
                } else {
                    false
                }
            });
        if !stored {
            self.spawn_item_entity_in(dim, stack, pos, 10);
        }
    }

    pub(in crate::server::level) fn pickup_piglin_item(
        &mut self,
        id: EntityId,
        item_eid: EntityId,
    ) {
        let dim = self.entity_dimension(id);
        let nugget_id = GameRegistries::global().item_id("minecraft:gold_nugget");
        let taken = {
            let Some(item) = self.entities.query_one_mut::<&mut ItemEntityData>(item_eid) else {
                return;
            };
            if item.pickup_delay_ticks != 0 || item.stack.is_empty() || !is_loved_item(&item.stack)
            {
                return;
            }
            if Some(item.stack.item_id) == nugget_id {
                std::mem::take(&mut item.stack)
            } else {
                item.stack.split(1)
            }
        };
        let empty_now = self
            .entities
            .get_comp::<ItemEntityData>(item_eid)
            .is_some_and(|d| d.stack.is_empty());
        if empty_now {
            self.entities.despawn(item_eid);
            self.untrack_and_notify_removed(&dim, &[item_eid]);
        } else if let Some(data) = self.entities.get_comp::<ItemEntityData>(item_eid) {
            self.marine_sync(
                item_eid,
                (
                    crate::protocol::entity_data::DATA_ITEM,
                    EntityDataValue::ItemStack(data.stack.clone()),
                ),
            );
        }
        let prev = self.piglin_offhand(id);
        if !prev.is_empty()
            && let Some(pos) = self.entity_position(id)
        {
            self.spawn_item_entity_in(&dim, prev, pos, 10);
        }
        self.set_mob_off_hand(id, taken);
        if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(id) {
            brain.set_memory_with_expiry(Mem::AdmiringItem, MemoryValue::Bool(true), 119);
            brain.erase_memory(Mem::WalkTarget);
        }
        if let Some(mut nav) = self.entities.get_comp_mut::<MobNavigation>(id) {
            nav.stop();
        }
    }

    pub(in crate::server::level) fn piglin_on_kill(
        &mut self,
        killer_id: EntityId,
        victim_kind: MobKind,
        victim_pos: Vec3,
    ) {
        if self.mob_kind(killer_id) != Some(MobKind::Piglin) {
            return;
        }
        if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(killer_id) {
            brain.set_memory_with_expiry(
                Mem::CelebrateLocation,
                MemoryValue::BlockPos(victim_pos.block_pos()),
                300,
            );
            if victim_kind == crate::entity::ai::HOGLIN {
                brain.set_memory_with_expiry(Mem::HuntedRecently, MemoryValue::Bool(true), 1200);
                if self.current_tick.is_multiple_of(10) {
                    brain.set_memory_with_expiry(Mem::Dancing, MemoryValue::Bool(true), 300);
                }
            }
        }
    }
}

impl BrainTickContext<'_> {
    pub(super) fn sense_piglin_specific(&mut self, brain: &mut MobBrain, brute: bool) {
        let mob_pos = self.mob_pos();
        let origin = mob_pos.block_pos();
        if !brute {
            let mut best_repellent: Option<(i32, BlockPos)> = None;
            for dx in -8..=8 {
                for dz in -8..=8 {
                    for dy in -4..=4 {
                        let bp = origin.offset(dx, dy, dz);
                        if self.cache.is_loaded(bp.chunk_pos())
                            && is_valid_piglin_repellent(self.cache.get_block(bp))
                        {
                            let d = dx.abs() + dy.abs() + dz.abs();
                            if best_repellent.is_none_or(|(bd, _)| d < bd) {
                                best_repellent = Some((d, bp));
                            }
                        }
                    }
                }
            }
            if let Some((_, bp)) = best_repellent {
                brain.set_memory(Mem::NearestRepellent, MemoryValue::BlockPos(bp));
            } else {
                brain.erase_memory(Mem::NearestRepellent);
            }
        }
        let visible: Vec<EntityId> = match brain.get_memory(Mem::NearestVisibleLivingEntities) {
            Some(MemoryValue::EntityList(ids)) => ids.clone(),
            _ => Vec::new(),
        };
        let all_near: Vec<EntityId> = match brain.get_memory(Mem::NearestLivingEntities) {
            Some(MemoryValue::EntityList(ids)) => ids.clone(),
            _ => Vec::new(),
        };
        let mut nemesis: Option<EntityId> = None;
        let mut huntable_hoglin: Option<EntityId> = None;
        let mut baby_hoglin: Option<EntityId> = None;
        let mut zombified: Option<EntityId> = None;
        let mut player_no_gold: Option<EntityId> = None;
        let mut player_loved: Option<EntityId> = None;
        let mut visible_adult_hoglins = 0i32;
        let mut visible_adult_piglins = Vec::new();
        for id in visible {
            if let Some(kind) = self.level.mob_kind(id) {
                if kind == crate::entity::ai::HOGLIN {
                    let baby = self.level.mob_is_baby(id).unwrap_or(false);
                    if baby {
                        if baby_hoglin.is_none() {
                            baby_hoglin = Some(id);
                        }
                    } else {
                        visible_adult_hoglins += 1;
                        let huntable = self
                            .level
                            .entities
                            .get_comp::<crate::entity::components::HoglinState>(id)
                            .is_none_or(|h| !h.cannot_be_hunted);
                        if huntable_hoglin.is_none() && huntable {
                            huntable_hoglin = Some(id);
                        }
                    }
                } else if kind == crate::entity::ai::PIGLIN_BRUTE {
                    visible_adult_piglins.push(id);
                } else if kind == MobKind::Piglin {
                    if self.level.mob_is_baby(id) != Some(true) {
                        visible_adult_piglins.push(id);
                    }
                } else if nemesis.is_none() && is_nemesis_kind(kind) {
                    nemesis = Some(id);
                } else if zombified.is_none() && is_zombified_kind(kind) {
                    zombified = Some(id);
                }
            } else if !brute && self.level.entities.player(id).is_some() {
                if player_no_gold.is_none()
                    && !self.level.player_wearing_safe_gold_armor(id)
                    && self.level.valid_mob_attack(self.mob_id, id)
                {
                    player_no_gold = Some(id);
                }
                if player_loved.is_none()
                    && self
                        .level
                        .with_player(id, |p| p.game_mode != GameMode::Spectator)
                        .unwrap_or(false)
                    && self.level.player_holding_loved_item(id)
                {
                    player_loved = Some(id);
                }
            }
        }
        let nearby_adult_piglins: Vec<EntityId> = all_near
            .into_iter()
            .filter(|&id| {
                self.level
                    .mob_kind(id)
                    .is_some_and(MobKind::is_abstract_piglin)
                    && self.level.mob_is_baby(id) != Some(true)
            })
            .collect();
        if let Some(n) = nemesis {
            brain.set_memory(Mem::NearestVisibleNemesis, MemoryValue::Entity(n));
        } else {
            brain.erase_memory(Mem::NearestVisibleNemesis);
        }
        brain.set_memory(
            Mem::NearbyAdultPiglins,
            MemoryValue::EntityList(nearby_adult_piglins),
        );
        if !brute {
            if let Some(h) = huntable_hoglin {
                brain.set_memory(Mem::NearestVisibleHuntableHoglin, MemoryValue::Entity(h));
            } else {
                brain.erase_memory(Mem::NearestVisibleHuntableHoglin);
            }
            if let Some(bh) = baby_hoglin {
                brain.set_memory(Mem::NearestVisibleBabyHoglin, MemoryValue::Entity(bh));
            } else {
                brain.erase_memory(Mem::NearestVisibleBabyHoglin);
            }
            if let Some(z) = zombified {
                brain.set_memory(Mem::NearestVisibleZombified, MemoryValue::Entity(z));
            } else {
                brain.erase_memory(Mem::NearestVisibleZombified);
            }
            if let Some(p) = player_no_gold {
                brain.set_memory(
                    Mem::NearestTargetablePlayerNotWearingGold,
                    MemoryValue::Entity(p),
                );
            } else {
                brain.erase_memory(Mem::NearestTargetablePlayerNotWearingGold);
            }
            if let Some(p) = player_loved {
                brain.set_memory(Mem::NearestPlayerHoldingWantedItem, MemoryValue::Entity(p));
            } else {
                brain.erase_memory(Mem::NearestPlayerHoldingWantedItem);
            }
            brain.set_memory(
                Mem::VisibleAdultPiglinCount,
                MemoryValue::Int(visible_adult_piglins.len() as i32),
            );
            brain.set_memory(
                Mem::VisibleAdultHoglinCount,
                MemoryValue::Int(visible_adult_hoglins),
            );
            brain.set_memory(
                Mem::NearestVisibleAdultPiglins,
                MemoryValue::EntityList(visible_adult_piglins),
            );
        }
    }

    fn resolve_angry_target(&self, brain: &MobBrain) -> Option<EntityId> {
        let MemoryValue::Uuid(uuid) = brain.get_memory(Mem::AngryAt)? else {
            return None;
        };
        self.level
            .entities
            .query::<(&EntityIdentity, &LivingStats)>()
            .iter()
            .find(|(e, l)| e.dimension == self.dim_id && !l.dead && e.uuid == *uuid)
            .map(|(e, _)| e.id)
    }

    fn is_near_zombified(&self, brain: &MobBrain) -> Option<EntityId> {
        let MemoryValue::Entity(zid) = brain.get_memory(Mem::NearestVisibleZombified)? else {
            return None;
        };
        let zpos = self.level.entity_position(*zid)?;
        (self.mob_pos().distance_squared(zpos) < 36.0).then_some(*zid)
    }

    fn find_piglin_attack_target(&self, brain: &MobBrain, brute: bool) -> Option<EntityId> {
        if !brute
            && (self.level.mob_is_baby(self.mob_id) == Some(true)
                || self.is_near_zombified(brain).is_some())
        {
            return None;
        }
        if let Some(angry) = self.resolve_angry_target(brain)
            && self.level.valid_mob_attack(self.mob_id, angry)
        {
            return Some(angry);
        }
        if brute {
            if let Some(MemoryValue::Entity(p)) =
                brain.get_memory(Mem::NearestVisibleAttackablePlayer)
                && self.level.valid_mob_attack(self.mob_id, *p)
            {
                return Some(*p);
            }
            if let Some(MemoryValue::Entity(n)) = brain.get_memory(Mem::NearestVisibleNemesis)
                && self.level.valid_mob_attack(self.mob_id, *n)
            {
                return Some(*n);
            }
            return None;
        }
        if brain.has_memory_value(Mem::UniversalAnger)
            && let Some(MemoryValue::Entity(p)) =
                brain.get_memory(Mem::NearestVisibleAttackablePlayer)
            && self.level.valid_mob_attack(self.mob_id, *p)
        {
            return Some(*p);
        }
        if let Some(MemoryValue::Entity(n)) = brain.get_memory(Mem::NearestVisibleNemesis)
            && self.level.valid_mob_attack(self.mob_id, *n)
        {
            return Some(*n);
        }
        if let Some(MemoryValue::Entity(p)) =
            brain.get_memory(Mem::NearestTargetablePlayerNotWearingGold)
            && self.level.valid_mob_attack(self.mob_id, *p)
        {
            return Some(*p);
        }
        None
    }

    fn piglin_step_combat(&mut self, brain: &mut MobBrain, target_id: EntityId, brute: bool) {
        let Some(tpos) = self.level.entity_position(target_id) else {
            return;
        };
        let pos = self.mob_pos();
        let d2 = pos.distance_squared(tpos);
        let main = self.level.helper_hand(self.mob_id);
        let crossbow = !brute && is_crossbow(&main);
        brain.set_memory(
            Mem::LookTarget,
            MemoryValue::LookTarget(BrainPositionTarget::Entity {
                id: target_id,
                track_eye: true,
            }),
        );
        if crossbow {
            let eye = Vec3::new(pos.x, pos.y + 1.79, pos.z);
            let target_eye = self.level.target_eye(target_id, tpos);
            let visible = mob_has_line_of_sight_cached(self.cache, eye, target_eye);
            if d2 < 25.0 && visible {
                // BackUpIfTooClose
                let dx = pos.x - tpos.x;
                let dz = pos.z - tpos.z;
                let len = dx.hypot(dz).max(1e-6);
                let away =
                    Vec3::new(pos.x + dx / len * 5.0, pos.y, pos.z + dz / len * 5.0).block_pos();
                brain.set_memory(
                    Mem::WalkTarget,
                    MemoryValue::WalkTarget(BrainWalkTarget {
                        target: BrainPositionTarget::Block(away),
                        speed_modifier: 0.75,
                        close_enough_dist: 1,
                    }),
                );
            } else if d2 > 100.0 || !visible {
                brain.set_memory(
                    Mem::WalkTarget,
                    MemoryValue::WalkTarget(BrainWalkTarget {
                        target: BrainPositionTarget::Entity {
                            id: target_id,
                            track_eye: false,
                        },
                        speed_modifier: 1.0,
                        close_enough_dist: 1,
                    }),
                );
            } else {
                brain.erase_memory(Mem::WalkTarget);
                self.stop_navigation();
            }
            if let Some(mut ps) = self.level.entities.get_comp_mut::<PiglinState>(self.mob_id) {
                if ps.crossbow_cooldown > 0 {
                    ps.crossbow_cooldown -= 1;
                    ps.charging_crossbow = false;
                } else if visible && d2 <= 256.0 {
                    ps.charging_crossbow = true;
                    ps.crossbow_charge_ticks += 1;
                    if ps.crossbow_charge_ticks >= 25 {
                        ps.crossbow_charge_ticks = 0;
                        ps.charging_crossbow = false;
                        ps.crossbow_cooldown = 20;
                        let dx = target_eye.x - eye.x;
                        let dy = target_eye.y - eye.y + d2.sqrt() * 0.2;
                        let dz = target_eye.z - eye.z;
                        let len = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-6);
                        let vel = Vec3::new(dx / len * 1.6, dy / len * 1.6, dz / len * 1.6);
                        self.side_effects.ranged_shots.push((
                            self.dim_id.clone(),
                            self.mob_id,
                            eye,
                            vel,
                            ProjectileKind::Arrow,
                        ));
                    }
                } else {
                    ps.charging_crossbow = false;
                    ps.crossbow_charge_ticks = 0;
                }
            }
            return;
        }
        // Melee combat
        let reach = (self.collider.half_width * 2.0 + 0.85).powi(2).max(4.5);
        if d2 <= reach {
            brain.erase_memory(Mem::WalkTarget);
            self.stop_navigation();
            let can_hit = self
                .level
                .entities
                .get_comp_mut::<PiglinState>(self.mob_id)
                .is_some_and(|mut ps| {
                    if ps.attack_cooldown > 0 {
                        ps.attack_cooldown -= 1;
                        false
                    } else {
                        ps.attack_cooldown = 20;
                        true
                    }
                });
            if can_hit {
                let dmg = self.mob_kind.attack_damage();
                self.melee_attacks.push((self.mob_id, target_id, dmg));
            }
        } else {
            brain.set_memory(
                Mem::WalkTarget,
                MemoryValue::WalkTarget(BrainWalkTarget {
                    target: BrainPositionTarget::Entity {
                        id: target_id,
                        track_eye: false,
                    },
                    speed_modifier: 1.0,
                    close_enough_dist: 0,
                }),
            );
            if let Some(mut ps) = self.level.entities.get_comp_mut::<PiglinState>(self.mob_id) {
                ps.attack_cooldown = ps.attack_cooldown.saturating_sub(1);
            }
        }
    }

    pub(super) fn update_piglin(
        &mut self,
        brain: &mut MobBrain,
        rng: &mut LegacyRandomSource,
        brute: bool,
    ) {
        let id = self.mob_id;
        // StopBeingAngryIfTargetDead
        if brain.has_memory_value(Mem::AngryAt) && self.resolve_angry_target(brain).is_none() {
            brain.erase_memory(Mem::AngryAt);
        }
        if !brute {
            // Core: avoidZombified & babyAvoidNemesis
            if let Some(zid) = self.is_near_zombified(brain) {
                brain.erase_memory(Mem::AttackTarget);
                brain.set_memory_with_expiry(
                    Mem::AvoidTarget,
                    MemoryValue::Entity(zid),
                    100 + i64::from(rng.next_u32_bounded(41)),
                );
            } else if self.level.mob_is_baby(id) == Some(true)
                && let Some(MemoryValue::Entity(nid)) =
                    brain.get_memory(Mem::NearestVisibleNemesis).cloned()
            {
                brain.set_memory_with_expiry(
                    Mem::AvoidTarget,
                    MemoryValue::Entity(nid),
                    100 + i64::from(rng.next_u32_bounded(41)),
                );
            }
            // Core: StopHoldingItemIfNoLongerAdmiring -> completes 119-tick barter!
            let offhand = self.level.piglin_offhand(id);
            if !offhand.is_empty() && !brain.has_memory_value(Mem::AdmiringItem) {
                let target_pos = brain
                    .get_memory(Mem::NearestVisiblePlayer)
                    .and_then(|v| match v {
                        MemoryValue::Entity(pid) => self.level.entity_position(*pid),
                        _ => None,
                    })
                    .unwrap_or_else(|| self.mob_pos());
                self.side_effects
                    .piglin_barter_finish
                    .push((id, self.dim_id.clone(), target_pos));
            }
            // Core: StartAdmiringItemIfSeen & ground pickup
            if offhand.is_empty()
                && !brain.has_memory_value(Mem::AdmiringDisabled)
                && !brain.has_memory_value(Mem::AdmiringItem)
                && let Some(MemoryValue::Entity(item_eid)) =
                    brain.get_memory(Mem::NearestVisibleWantedItem).cloned()
                && let Some((ipos, stack)) = self
                    .level
                    .entities
                    .query_one::<(&Transform, &ItemEntityData)>(item_eid)
                    .get()
                    .ok()
                    .map(|(tf, d)| (tf.position, d.stack.clone()))
                && is_loved_item(&stack)
                && self.mob_pos().distance_squared(ipos) <= 81.0
            {
                brain.set_memory_with_expiry(Mem::AdmiringItem, MemoryValue::Bool(true), 119);
            }
            if offhand.is_empty()
                && brain.has_memory_value(Mem::AdmiringItem)
                && let Some(MemoryValue::Entity(item_eid)) =
                    brain.get_memory(Mem::NearestVisibleWantedItem).cloned()
                && let Some((ipos, stack)) = self
                    .level
                    .entities
                    .query_one::<(&Transform, &ItemEntityData)>(item_eid)
                    .get()
                    .ok()
                    .map(|(tf, d)| (tf.position, d.stack.clone()))
                && is_loved_item(&stack)
            {
                let d2 = self.mob_pos().distance_squared(ipos);
                if d2 > 81.0 {
                    brain.erase_memory(Mem::AdmiringItem);
                } else if d2 <= 2.25 && self.level.level_data.mob_griefing {
                    self.side_effects.piglin_pickups.push((id, item_eid));
                } else {
                    brain.set_memory(
                        Mem::WalkTarget,
                        MemoryValue::WalkTarget(BrainWalkTarget {
                            target: BrainPositionTarget::Block(ipos.block_pos()),
                            speed_modifier: 1.0,
                            close_enough_dist: 0,
                        }),
                    );
                }
            }
            // StartHuntingHoglin
            let can_hunt = self.level.mob_is_baby(id) != Some(true)
                && self
                    .level
                    .entities
                    .get_comp::<PiglinState>(id)
                    .is_none_or(|p| !p.cannot_hunt);
            if can_hunt
                && !brain.has_memory_value(Mem::HuntedRecently)
                && !brain.has_memory_value(Mem::AttackTarget)
                && !brain.has_memory_value(Mem::AvoidTarget)
                && let Some(MemoryValue::Entity(hoglin_id)) =
                    brain.get_memory(Mem::NearestVisibleHuntableHoglin).cloned()
                && let Some(uuid) = self.level.entity_uuid(hoglin_id)
            {
                brain.set_memory_with_expiry(Mem::AngryAt, MemoryValue::Uuid(uuid), 600);
                brain.set_memory_with_expiry(
                    Mem::HuntedRecently,
                    MemoryValue::Bool(true),
                    600 + i64::from(rng.next_u32_bounded(1801)),
                );
            }
        }
        // Attack target selection & validation
        let prev_act = brain.active_non_core_activity().unwrap_or(Activity::Idle);
        let prev_target = match brain.get_memory(Mem::AttackTarget) {
            Some(MemoryValue::Entity(tid)) => Some(*tid),
            _ => None,
        };
        let desired_target = self.find_piglin_attack_target(brain, brute);
        if let Some(target_id) = desired_target {
            brain.set_memory(Mem::AttackTarget, MemoryValue::Entity(target_id));
            self.set_combat_target_mirror(Some(target_id));
        } else {
            brain.erase_memory(Mem::AttackTarget);
            self.set_combat_target_mirror(None);
        }
        // Activity selection
        if brute {
            brain.set_active_activity_to_first_valid(&[Activity::Fight, Activity::Idle]);
        } else {
            brain.set_active_activity_to_first_valid(&[
                Activity::AdmireItem,
                Activity::Fight,
                Activity::Avoid,
                Activity::Celebrate,
                Activity::Ride,
                Activity::Idle,
            ]);
            if !brain.has_memory_value(Mem::CelebrateLocation) {
                brain.erase_memory(Mem::Dancing);
            }
        }
        let act = brain.active_non_core_activity().unwrap_or(Activity::Idle);
        if (prev_act != act
            && matches!(
                act,
                Activity::Fight | Activity::Avoid | Activity::AdmireItem
            ))
            || prev_target != desired_target
        {
            brain.erase_memory(Mem::WalkTarget);
            brain.erase_memory(Mem::Path);
            self.stop_navigation();
        }
        match act {
            Activity::Fight => {
                if let Some(MemoryValue::Entity(tid)) = brain.get_memory(Mem::AttackTarget).cloned()
                {
                    self.piglin_step_combat(brain, tid, brute);
                }
            }
            Activity::Avoid => {
                if let Some(MemoryValue::Entity(aid)) = brain.get_memory(Mem::AvoidTarget).cloned()
                {
                    let stop = self.level.mob_kind(aid) == Some(crate::entity::ai::HOGLIN) && {
                        let p = match brain.get_memory(Mem::VisibleAdultPiglinCount) {
                            Some(MemoryValue::Int(n)) => *n + 1,
                            _ => 1,
                        };
                        let h = match brain.get_memory(Mem::VisibleAdultHoglinCount) {
                            Some(MemoryValue::Int(n)) => *n,
                            _ => 0,
                        };
                        p >= h
                    };
                    if stop {
                        brain.erase_memory(Mem::AvoidTarget);
                    } else if let Some(apos) = self.level.entity_position(aid) {
                        let pos = self.mob_pos();
                        if pos.distance_squared(apos) < 144.0 {
                            let dx = pos.x - apos.x;
                            let dz = pos.z - apos.z;
                            let len = dx.hypot(dz).max(1e-6);
                            let dest =
                                Vec3::new(pos.x + dx / len * 8.0, pos.y, pos.z + dz / len * 8.0)
                                    .block_pos();
                            brain.set_memory(
                                Mem::WalkTarget,
                                MemoryValue::WalkTarget(BrainWalkTarget {
                                    target: BrainPositionTarget::Block(dest),
                                    speed_modifier: 1.0,
                                    close_enough_dist: 1,
                                }),
                            );
                        }
                    }
                }
            }
            Activity::Idle | Activity::Celebrate => {
                if !brute
                    && let Some(MemoryValue::BlockPos(rep)) =
                        brain.get_memory(Mem::NearestRepellent).cloned()
                {
                    let pos = self.mob_pos();
                    let rpos = Vec3::new(rep.x as f64 + 0.5, rep.y as f64, rep.z as f64 + 0.5);
                    if pos.distance_squared(rpos) < 64.0 {
                        let dx = pos.x - rpos.x;
                        let dz = pos.z - rpos.z;
                        let len = dx.hypot(dz).max(1e-6);
                        let dest = Vec3::new(pos.x + dx / len * 8.0, pos.y, pos.z + dz / len * 8.0)
                            .block_pos();
                        brain.set_memory(
                            Mem::WalkTarget,
                            MemoryValue::WalkTarget(BrainWalkTarget {
                                target: BrainPositionTarget::Block(dest),
                                speed_modifier: 1.0,
                                close_enough_dist: 1,
                            }),
                        );
                    }
                }
            }
            _ => {}
        }
        // Sync aggressive / charging / dancing metadata flags
        let aggressive = brain.has_memory_value(Mem::AttackTarget);
        let dancing = !brute && brain.has_memory_value(Mem::Dancing);
        if let Some(mut core) = self.level.entities.get_comp_mut::<MobCore>(id)
            && core.aggressive != aggressive
        {
            core.aggressive = aggressive;
            let flags = core.synced_flags();
            self.metadata_broadcasts.push((
                self.dim_id.clone(),
                id,
                vec![(DATA_MOB_FLAGS, EntityDataValue::Byte(flags))],
            ));
        }
        if let Some(mut ps) = self.level.entities.get_comp_mut::<PiglinState>(id) {
            if !aggressive {
                ps.charging_crossbow = false;
                ps.crossbow_charge_ticks = 0;
            }
            ps.dancing = dancing;
            let mut entries = Vec::new();
            if ps.immune_to_zombification != ps.synced_immune {
                ps.synced_immune = ps.immune_to_zombification;
                entries.push((16, EntityDataValue::Boolean(ps.immune_to_zombification)));
            }
            if !brute && ps.charging_crossbow != ps.synced_charging {
                ps.synced_charging = ps.charging_crossbow;
                entries.push((18, EntityDataValue::Boolean(ps.charging_crossbow)));
            }
            if !brute && ps.dancing != ps.synced_dancing {
                ps.synced_dancing = ps.dancing;
                entries.push((19, EntityDataValue::Boolean(ps.dancing)));
            }
            if !entries.is_empty() {
                self.metadata_broadcasts
                    .push((self.dim_id.clone(), id, entries));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a8_piglin_barter_components() {
        let mut rng = LegacyRandomSource::new(42);
        let tables = crate::core::GameplayTables::global();
        let soul = tables.enchantment_id("minecraft:soul_speed").unwrap() as u16;
        let mut seen = [false; 5];
        for _ in 0..2048 {
            let stack = roll_piglin_barter(&mut rng);
            let c = stack.components();
            let is = |name| GameRegistries::global().item_id(name) == Some(stack.item_id);
            assert!(!is("minecraft:book"));
            if is("minecraft:enchanted_book") || is("minecraft:iron_boots") {
                let boots = is("minecraft:iron_boots");
                let ench = if boots {
                    &c.enchantments
                } else {
                    &c.stored_enchantments
                };
                assert!(matches!(ench.as_slice(),[(id,1..=3)] if *id==soul));
                seen[usize::from(boots)] = true;
            } else if is("minecraft:potion") || is("minecraft:splash_potion") {
                let idx = match (is("minecraft:splash_potion"), c.potion_id.as_deref()) {
                    (true, Some("minecraft:fire_resistance")) => 2,
                    (false, Some("minecraft:fire_resistance")) => 3,
                    (false, Some("minecraft:water")) => 4,
                    other => panic!("{other:?}"),
                };
                seen[idx] = true;
            }
        }
        assert_eq!(seen, [true; 5]);
    }
}
