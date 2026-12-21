//! MobEffect application and experience helpers (Phase 5 Step 10).

use crate::core::{GameplayTables, Identifier};
use crate::entity::{ActiveEffect, EntityId};
use crate::protocol::packets::{
    encode_remove_mob_effect, encode_set_experience, encode_update_mob_effect, ids,
};

use super::{OutboundPacket, ServerLevel};

impl ServerLevel {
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
        let Some(entity) = self.entities.get_mut(&entity_id) else {
            return;
        };
        let Some(player) = entity.player.as_mut() else {
            return;
        };
        if let Some(existing) = player
            .effects
            .iter_mut()
            .find(|effect| effect.effect_id == effect_id)
        {
            existing.duration = duration;
            existing.amplifier = amplifier;
        } else {
            player
                .effects
                .push(ActiveEffect::new(effect_id, duration, amplifier));
        }
        let flags = 0x02 | 0x04;
        self.broadcast(OutboundPacket::new(
            ids::PLAY_CB_UPDATE_MOB_EFFECT,
            encode_update_mob_effect(entity_id, effect_id, amplifier, duration, flags),
        ));
    }

    pub fn remove_effect(&mut self, entity_id: EntityId, effect_name: &str) {
        let Some(effect_id) = GameplayTables::global().mob_effect_id(effect_name) else {
            return;
        };
        if let Some(player) = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
        {
            player
                .effects
                .retain(|effect| effect.effect_id != effect_id);
        }
        self.broadcast(OutboundPacket::new(
            ids::PLAY_CB_REMOVE_MOB_EFFECT,
            encode_remove_mob_effect(entity_id, effect_id),
        ));
    }

    pub fn clear_effects(&mut self, entity_id: EntityId) {
        let ids_removed: Vec<u32> = self
            .entities
            .get_mut(&entity_id)
            .and_then(|e| e.player.as_mut())
            .map(|p| {
                let ids: Vec<u32> = p.effects.iter().map(|e| e.effect_id).collect();
                p.effects.clear();
                ids
            })
            .unwrap_or_default();
        for effect_id in ids_removed {
            self.broadcast(OutboundPacket::new(
                ids::PLAY_CB_REMOVE_MOB_EFFECT,
                encode_remove_mob_effect(entity_id, effect_id),
            ));
        }
    }

    /// Adds experience, levels up using vanilla thresholds, and sends `SetExperience`.
    pub fn add_xp(&mut self, entity_id: EntityId, amount: i32) {
        if amount <= 0 {
            return;
        }
        let (progress, level, total) = {
            let Some(player) = self
                .entities
                .get_mut(&entity_id)
                .and_then(|e| e.player.as_mut())
            else {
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
