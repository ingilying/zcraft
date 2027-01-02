//! MobEffect application and experience helpers (Phase 5 Step 10).

use crate::core::{GameplayTables, Identifier};
use crate::entity::{ActiveEffect, EntityId};
use crate::protocol::packets::{
    AttributeModifier, AttributeOperation, AttributeSnapshot, attribute_ids,
    encode_remove_mob_effect, encode_set_experience, encode_update_attributes,
    encode_update_mob_effect, ids,
};

use super::{OutboundPacket, ServerLevel};

/// Attached only while a server-simulated mob has active effects.
#[derive(Default)]
pub(super) struct MobMotionEffects(pub Vec<ActiveEffect>);

impl ServerLevel {
    fn entity_effects_mut(&mut self, id: EntityId) -> Option<&mut Vec<ActiveEffect>> {
        let (player, mob) = self.entities.query_one_mut::<(
            Option<&mut crate::entity::PlayerState>,
            Option<&mut MobMotionEffects>,
        )>(id)?;
        player
            .map(|p| &mut p.0.effects)
            .or_else(|| mob.map(|m| &mut m.0))
    }

    /// Applies or refreshes a status effect and broadcasts `UpdateMobEffect`.
    pub fn apply_effect(
        &mut self,
        entity_id: EntityId,
        effect_name: &str,
        duration: i32,
        amplifier: i32,
    ) {
        let Some(effect_id) = GameplayTables::global().mob_effect_id(effect_name) else {
            return;
        };
        if let Some(kind) = self.mob_kind(entity_id) {
            if kind.is_nautilus() && effect_name == "minecraft:poison" {
                return;
            }
            if kind.is_spider() && effect_name == "minecraft:poison" {
                let dim = self.entity_dimension(entity_id);
                let immune = self
                    .dimensions
                    .get(&dim)
                    .and_then(|d| d.runtime.spiders_immune_to_poison_effect)
                    .unwrap_or(true);
                if immune {
                    return;
                }
            }
            if kind == crate::entity::ai::PARCHED && effect_name == "minecraft:weakness" {
                return;
            }
            if kind == crate::entity::MobKind::WitherSkeleton && effect_name == "minecraft:wither" {
                let dim = self.entity_dimension(entity_id);
                let immune = self
                    .dimensions
                    .get(&dim)
                    .and_then(|d| d.runtime.wither_skeleton_immune_to_wither_effect)
                    .unwrap_or(true);
                if immune {
                    return;
                }
            }
            if effect_name == "minecraft:infested"
                && crate::core::TagRegistry::global()
                    .has_entity_tag("minecraft:immune_to_infested", kind.entity_type_name())
            {
                return;
            }
            if matches!(effect_name, "minecraft:poison" | "minecraft:regeneration")
                && crate::core::TagRegistry::global().has_entity_tag(
                    "minecraft:ignores_poison_and_regen",
                    kind.entity_type_name(),
                )
            {
                return;
            }
            if !matches!(
                effect_name,
                "minecraft:levitation"
                    | "minecraft:slow_falling"
                    | "minecraft:dolphins_grace"
                    | "minecraft:poison"
                    | "minecraft:regeneration"
                    | "minecraft:slowness"
                    | "minecraft:weakness"
                    | "minecraft:wither"
                    | "minecraft:hunger"
                    | "minecraft:strength"
                    | "minecraft:speed"
                    | "minecraft:water_breathing"
                    | "minecraft:fire_resistance"
                    | "minecraft:nausea"
            ) {
                return;
            }
            if self
                .entities
                .get_comp::<MobMotionEffects>(entity_id)
                .is_none()
            {
                self.entities
                    .insert_one(entity_id, MobMotionEffects::default());
            }
        }
        let Some(effects) = self.entity_effects_mut(entity_id) else {
            return;
        };
        if let Some(existing) = effects.iter_mut().find(|e| e.effect_id == effect_id) {
            existing.duration = duration;
            existing.amplifier = amplifier;
        } else {
            effects.push(ActiveEffect::new(effect_id, duration, amplifier));
        }
        let flags = 0x02 | 0x04;
        let dim = self.entity_dimension(entity_id).to_owned();
        self.broadcast_to_observers(
            &dim,
            entity_id,
            true,
            OutboundPacket::new(
                ids::PLAY_CB_UPDATE_MOB_EFFECT,
                encode_update_mob_effect(entity_id, effect_id, amplifier, duration, flags),
            ),
        );
        self.sync_player_attributes(entity_id);
    }

    /// Returns whether `entity_id` currently has an active status effect named `effect_name`.
    pub fn has_effect(&self, entity_id: EntityId, effect_name: &str) -> bool {
        let Some(effect_id) = GameplayTables::global().mob_effect_id(effect_name) else {
            return false;
        };
        if let Some(player) = self.entities.player(entity_id) {
            return player.effects.iter().any(|e| e.effect_id == effect_id);
        }
        self.entities
            .get_comp::<MobMotionEffects>(entity_id)
            .is_some_and(|m| m.0.iter().any(|e| e.effect_id == effect_id))
    }

    /// Removes a status effect from `entity_id` and broadcasts `RemoveMobEffect`.
    pub fn remove_effect(&mut self, entity_id: EntityId, effect_name: &str) {
        let Some(effect_id) = GameplayTables::global().mob_effect_id(effect_name) else {
            return;
        };
        if let Some(effects) = self.entity_effects_mut(entity_id) {
            effects.retain(|e| e.effect_id != effect_id);
            if effects.is_empty() && self.mob_kind(entity_id).is_some() {
                self.entities.remove_one::<MobMotionEffects>(entity_id);
            }
        }
        let dim = self.entity_dimension(entity_id).to_owned();
        self.broadcast_to_observers(
            &dim,
            entity_id,
            true,
            OutboundPacket::new(
                ids::PLAY_CB_REMOVE_MOB_EFFECT,
                encode_remove_mob_effect(entity_id, effect_id),
            ),
        );
        self.sync_player_attributes(entity_id);
    }

    pub fn clear_effects(&mut self, entity_id: EntityId) {
        let ids_removed: Vec<_> = self
            .entity_effects_mut(entity_id)
            .map(|effects| effects.drain(..).map(|e| e.effect_id).collect())
            .unwrap_or_default();
        let dim = self.entity_dimension(entity_id).to_owned();
        if self.mob_kind(entity_id).is_some() {
            self.entities.remove_one::<MobMotionEffects>(entity_id);
        }
        for effect_id in ids_removed {
            self.broadcast_to_observers(
                &dim,
                entity_id,
                true,
                OutboundPacket::new(
                    ids::PLAY_CB_REMOVE_MOB_EFFECT,
                    encode_remove_mob_effect(entity_id, effect_id),
                ),
            );
        }
        self.sync_player_attributes(entity_id);
    }

    /// Computes and pushes `ClientboundUpdateAttributesPacket (134)` for movement speed,
    /// max health, and armor/toughness derived from active status effects and equipped armor.
    pub(super) fn sync_player_attributes(&self, entity_id: EntityId) {
        let Some(player) = self.entities.player(entity_id) else {
            return;
        };
        let tables = GameplayTables::global();
        let speed_id = tables.mob_effect_id("minecraft:speed");
        let slowness_id = tables.mob_effect_id("minecraft:slowness");
        let health_boost_id = tables.mob_effect_id("minecraft:health_boost");

        let mut speed_mods = Vec::new();
        let mut health_mods = Vec::new();
        for eff in &player.effects {
            let level = f64::from(eff.amplifier + 1);
            if Some(eff.effect_id) == speed_id
                && let Ok(id) = Identifier::parse("minecraft:effect.speed")
            {
                speed_mods.push(AttributeModifier {
                    id,
                    amount: 0.2 * level,
                    operation: AttributeOperation::AddMultipliedTotal,
                });
            } else if Some(eff.effect_id) == slowness_id
                && let Ok(id) = Identifier::parse("minecraft:effect.slowness")
            {
                speed_mods.push(AttributeModifier {
                    id,
                    amount: -0.15 * level,
                    operation: AttributeOperation::AddMultipliedTotal,
                });
            } else if Some(eff.effect_id) == health_boost_id
                && let Ok(id) = Identifier::parse("minecraft:effect.health_boost")
            {
                health_mods.push(AttributeModifier {
                    id,
                    amount: 4.0 * level,
                    operation: AttributeOperation::AddValue,
                });
            }
        }

        let (armor, toughness) = crate::entity::combat::armor_totals(player.inventory.slots());
        let mut armor_mods = Vec::new();
        if armor > 0.0
            && let Ok(id) = Identifier::parse("minecraft:armor.equipped")
        {
            armor_mods.push(AttributeModifier {
                id,
                amount: f64::from(armor),
                operation: AttributeOperation::AddValue,
            });
        }
        let mut toughness_mods = Vec::new();
        if toughness > 0.0
            && let Ok(id) = Identifier::parse("minecraft:armor.toughness")
        {
            toughness_mods.push(AttributeModifier {
                id,
                amount: f64::from(toughness),
                operation: AttributeOperation::AddValue,
            });
        }

        let snapshots = vec![
            AttributeSnapshot {
                attribute_id: attribute_ids::MOVEMENT_SPEED,
                base: 0.1,
                modifiers: speed_mods,
            },
            AttributeSnapshot {
                attribute_id: attribute_ids::MAX_HEALTH,
                base: 20.0,
                modifiers: health_mods,
            },
            AttributeSnapshot {
                attribute_id: attribute_ids::ARMOR,
                base: 0.0,
                modifiers: armor_mods,
            },
            AttributeSnapshot {
                attribute_id: attribute_ids::ARMOR_TOUGHNESS,
                base: 0.0,
                modifiers: toughness_mods,
            },
        ];

        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_UPDATE_ATTRIBUTES,
                encode_update_attributes(entity_id, &snapshots),
            ),
        );
    }

    /// Adds experience, levels up using vanilla thresholds, and sends `SetExperience`.
    pub fn add_xp(&mut self, entity_id: EntityId, amount: i32) {
        if amount <= 0 {
            return;
        }
        let (progress, level, total) = {
            let Some(player) = self.entities.player_mut(entity_id) else {
                return;
            };
            player.total_xp = player.total_xp.saturating_add(amount);
            let needed = xp_to_next_level(player.xp_level);
            player.xp_progress += amount as f32 / needed as f32;
            while player.xp_progress >= 1.0 {
                player.xp_progress -= 1.0;
                player.xp_level += 1;
                let next_needed = xp_to_next_level(player.xp_level);
                player.xp_progress *= needed as f32 / next_needed as f32;
            }
            (player.xp_progress, player.xp_level, player.total_xp)
        };
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_SET_EXPERIENCE,
                encode_set_experience(progress, level, total),
            ),
        );
    }

    pub(super) fn apply_potion_effects_for_use(
        &mut self,
        entity_id: EntityId,
        potion: Option<String>,
    ) {
        let effects: Vec<(&str, i32, i32)> = match potion.as_deref() {
            Some("minecraft:strength") | Some("minecraft:long_strength") => {
                vec![("minecraft:strength", 3600, 0)]
            }
            Some("minecraft:strength_ii") => vec![("minecraft:strength", 1800, 1)],
            Some("minecraft:regeneration") | Some("minecraft:long_regeneration") => {
                vec![("minecraft:regeneration", 900, 0)]
            }
            Some("minecraft:regeneration_ii") => vec![("minecraft:regeneration", 450, 1)],
            Some("minecraft:swiftness") | Some("minecraft:long_swiftness") => {
                vec![("minecraft:speed", 3600, 0)]
            }
            Some("minecraft:poison") | Some("minecraft:long_poison") => {
                vec![("minecraft:poison", 900, 0)]
            }
            Some("minecraft:slow_falling") => vec![("minecraft:slow_falling", 1800, 0)],
            Some("minecraft:long_slow_falling") => vec![("minecraft:slow_falling", 4800, 0)],
            Some("minecraft:healing") => vec![("minecraft:regeneration", 100, 0)],
            _ => Vec::new(),
        };
        for (name, duration, amplifier) in effects {
            self.apply_effect(entity_id, name, duration, amplifier);
        }
        let _ = Identifier::parse("minecraft:overworld");
    }
}

fn xp_to_next_level(level: i32) -> i32 {
    if level >= 30 {
        112 + (level - 32) * 9
    } else if level >= 15 {
        37 + (level - 15) * 5
    } else {
        7 + level * 2
    }
    .max(1)
}
