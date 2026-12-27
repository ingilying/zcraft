//! Vanilla-style melee cooldown, critical hits, armor/toughness and enchantment protection
//! (Phase 5 Step 9).

use crate::core::GameplayTables;

use super::ItemStack;

/// Attack strength scale `s = clamp((ticks + 0.5) / (20 / attack_speed), 0, 1)`.
pub fn attack_strength(ticks_since_attack: u32, attack_speed: f32) -> f32 {
    let speed = attack_speed.max(0.1);
    let cooldown = 20.0 / speed;
    ((ticks_since_attack as f32 + 0.5) / cooldown).clamp(0.0, 1.0)
}

/// Vanilla base damage multiplier `0.2 + 0.8 * s^2`.
pub fn attack_damage_multiplier(strength: f32) -> f32 {
    let s = strength.clamp(0.0, 1.0);
    0.2 + 0.8 * s * s
}

/// Returns `(damage, is_critical)`.
pub fn compute_melee_damage(
    base_attack_damage: f32,
    ticks_since_attack: u32,
    attack_speed: f32,
    falling: bool,
    sprinting: bool,
) -> (f32, bool) {
    let s = attack_strength(ticks_since_attack, attack_speed);
    let mut damage = base_attack_damage * attack_damage_multiplier(s);
    let critical = s > 0.9 && falling && !sprinting;
    if critical {
        damage *= 1.5;
    }
    (damage, critical)
}

/// Vanilla armor + toughness damage mitigation:
/// `D' = D * (1 - min(20, max(A/5, A - 4D/(T+8))) / 25)`.
pub fn apply_armor(damage: f32, armor: f32, toughness: f32) -> f32 {
    if damage <= 0.0 || armor <= 0.0 {
        return damage.max(0.0);
    }
    let effective = (armor / 5.0)
        .max(armor - 4.0 * damage / (toughness + 8.0))
        .clamp(0.0, 20.0);
    damage * (1.0 - effective / 25.0)
}

/// Sums armor and toughness from the four armor slots (`5..=8`).
pub fn armor_totals(inventory_slots: &[ItemStack]) -> (f32, f32) {
    let tables = GameplayTables::global();
    let mut armor = 0.0;
    let mut toughness = 0.0;
    for slot in [5usize, 6, 7, 8] {
        if let Some(stack) = inventory_slots.get(slot)
            && !stack.is_empty()
        {
            let props = tables.item_props(stack.item_id);
            armor += props.armor;
            toughness += props.armor_toughness;
        }
    }
    (armor, toughness)
}

/// Extra melee damage from `minecraft:sharpness` (`(0.5 * level + 0.5) * strength`).
pub fn sharpness_bonus(weapon: &ItemStack, strength: f32) -> f32 {
    let Some(level) = super::mining::enchantment_level(weapon, "minecraft:sharpness") else {
        return 0.0;
    };
    if level == 0 {
        return 0.0;
    }
    (0.5 * f32::from(level) + 0.5) * strength.clamp(0.0, 1.0)
}

/// Protection enchantment power (EPF capped at 20) for non-fall physical combat.
pub fn protection_epf(stacks: &[&ItemStack]) -> u8 {
    protection_epf_for(stacks, false)
}

/// Damage-kind-aware Protection EPF (`is_fall = true` includes `minecraft:feather_falling` at 3x
/// weight per level alongside `minecraft:protection`; melee only counts `minecraft:protection`).
pub fn protection_epf_for(stacks: &[&ItemStack], is_fall: bool) -> u8 {
    let tables = GameplayTables::global();
    let mut epf = 0u32;
    for stack in stacks {
        if stack.is_empty() {
            continue;
        }
        for (ench_id, level) in &stack.components().enchantments {
            if let Some(name) = tables.enchantment_name(u32::from(*ench_id)) {
                let weight = if name == "minecraft:protection" {
                    1
                } else if is_fall && name == "minecraft:feather_falling" {
                    3
                } else {
                    0
                };
                epf += weight * u32::from(*level);
            }
        }
    }
    epf.min(20) as u8
}

pub(crate) fn blast_protection(slots: &[ItemStack]) -> u8 {
    slots[5..=8]
        .iter()
        .filter_map(|item| super::mining::enchantment_level(item, "minecraft:blast_protection"))
        .fold(0, u8::saturating_add)
}

pub fn apply_enchantment_protection(damage: f32, epf: u8) -> f32 {
    damage * (1.0 - f32::from(epf.min(20)) * 0.04)
}

pub fn apply_resistance(damage: f32, resistance_amplifier: Option<i32>) -> f32 {
    match resistance_amplifier {
        Some(amplifier) => damage * (1.0 - 0.2 * f32::from((amplifier + 1).min(4) as i8)).max(0.0),
        None => damage,
    }
}

/// Whether a shield block facing the attacker reduces the hit to zero.
pub fn shield_blocks_attack(
    victim_yaw: f32,
    victim_pos: (f64, f64, f64),
    attacker_pos: (f64, f64, f64),
) -> bool {
    let dx = attacker_pos.0 - victim_pos.0;
    let dz = attacker_pos.2 - victim_pos.2;
    let len = (dx * dx + dz * dz).sqrt();
    if len < 1e-6 {
        return true;
    }
    let yaw = f64::from(victim_yaw).to_radians();
    // MC yaw 0 looks toward +Z; forward vector is (-sin(yaw), cos(yaw)).
    let fx = -yaw.sin();
    let fz = yaw.cos();
    let dot = (dx / len) * fx + (dz / len) * fz;
    dot > 0.0
}
