//! Vanilla Minecraft 26.3 combat, damage source, armor mitigation, knockback,
//! and weapon attribute rules (aligned with `CombatRules`, `ArmorMaterials`,
//! `ToolMaterial`, `Player.attack`, and `LivingEntity.knockback`).
use super::Item;
use uuid::Uuid;

/// Player inventory armor slot indices (`5..=8` in the 46-slot player menu).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum ArmorSlot {
    Head = 5,
    Chest = 6,
    Legs = 7,
    Feet = 8,
}

impl ArmorSlot {
    pub const ALL: [Self; 4] = [Self::Head, Self::Chest, Self::Legs, Self::Feet];

    pub const fn inventory_index(self) -> usize {
        self as usize
    }

    pub const fn from_inventory_index(slot: usize) -> Option<Self> {
        match slot {
            5 => Some(Self::Head),
            6 => Some(Self::Chest),
            7 => Some(Self::Legs),
            8 => Some(Self::Feet),
            _ => None,
        }
    }
}

/// Vanilla 26.3 armor item protection statistics (`ArmorMaterials`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArmorStats {
    pub slot: ArmorSlot,
    pub defense: f32,
    pub toughness: f32,
    pub knockback_resistance: f32,
    pub equip_sound: &'static str,
}

/// Vanilla 26.3 melee weapon statistics (`ToolMaterial` / `Items`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponStats {
    pub attack_damage: f32,
    pub attack_speed: f32,
    pub durability_cost: u32,
}

impl WeaponStats {
    pub const UNARMED: Self = Self {
        attack_damage: 1.0,
        attack_speed: 4.0,
        durability_cost: 0,
    };
}

/// Unified damage cause shared across melee combat and environmental hazards.
#[derive(Debug, Clone, PartialEq)]
pub enum DamageCause {
    Melee {
        attacker: Uuid,
        attacker_entity_id: i32,
        attacker_name: String,
        critical: bool,
        sprint_knockback: bool,
        source_pos: [f64; 3],
        attacker_yaw: f32,
    },
    Fall,
    OutOfWorld,
    Starve,
    InFire,
    OnFire,
    Lava,
    Drown,
    InWall,
    Generic,
}

impl DamageCause {
    /// Vanilla `minecraft:damage_type` registry identifier for `ClientboundDamageEventPacket`.
    pub fn damage_type_key(&self) -> &'static str {
        match self {
            Self::Melee { .. } => "minecraft:player_attack",
            Self::Fall => "minecraft:fall",
            Self::OutOfWorld => "minecraft:out_of_world",
            Self::Starve => "minecraft:starve",
            Self::InFire => "minecraft:in_fire",
            Self::OnFire => "minecraft:on_fire",
            Self::Lava => "minecraft:lava",
            Self::Drown => "minecraft:drown",
            Self::InWall => "minecraft:in_wall",
            Self::Generic => "minecraft:generic",
        }
    }

    /// True if this damage type matches vanilla `DamageTypeTags.BYPASSES_ARMOR`.
    pub fn bypasses_armor(&self) -> bool {
        matches!(
            self,
            Self::Fall | Self::OutOfWorld | Self::Starve | Self::OnFire | Self::Drown | Self::InWall
        )
    }

    /// True if this damage type matches vanilla `DamageTypeTags.NO_KNOCKBACK`.
    pub fn no_knockback(&self) -> bool {
        !matches!(self, Self::Melee { .. })
    }

    /// Vanilla hurt sound identifier for a player taking this damage.
    pub fn hurt_sound(&self, final_damage: f32) -> &'static str {
        match self {
            Self::Drown => "minecraft:entity.player.hurt_drown",
            Self::InFire | Self::OnFire | Self::Lava => "minecraft:entity.player.hurt_on_fire",
            Self::Fall => {
                if final_damage > 4.0 {
                    "minecraft:entity.player.big_fall"
                } else {
                    "minecraft:entity.player.small_fall"
                }
            }
            _ => "minecraft:entity.player.hurt",
        }
    }

    /// Vanilla death chat message formatted for `victim_name`.
    pub fn death_message(&self, victim_name: &str) -> String {
        match self {
            Self::Melee { attacker_name, .. } => {
                format!("{victim_name} was slain by {attacker_name}")
            }
            Self::Fall => format!("{victim_name} fell from a high place"),
            Self::OutOfWorld => format!("{victim_name} fell out of the world"),
            Self::Starve => format!("{victim_name} starved to death"),
            Self::InFire => format!("{victim_name} went up in flames"),
            Self::OnFire => format!("{victim_name} burned to death"),
            Self::Lava => format!("{victim_name} tried to swim in lava"),
            Self::Drown => format!("{victim_name} drowned"),
            Self::InWall => format!("{victim_name} suffocated in a wall"),
            Self::Generic => format!("{victim_name} died"),
        }
    }
}

/// Resolve vanilla 26.3 armor stats for an item, or `None` if it is not equippable armor.
pub fn armor_stats(item: Item) -> Option<ArmorStats> {
    let name = item.name().strip_prefix("minecraft:").unwrap_or(item.name());
    if name == "turtle_helmet" {
        return Some(ArmorStats {
            slot: ArmorSlot::Head,
            defense: 2.0,
            toughness: 0.0,
            knockback_resistance: 0.0,
            equip_sound: "minecraft:item.armor.equip_turtle",
        });
    }
    if name == "elytra" {
        return Some(ArmorStats {
            slot: ArmorSlot::Chest,
            defense: 0.0,
            toughness: 0.0,
            knockback_resistance: 0.0,
            equip_sound: "minecraft:item.armor.equip_elytra",
        });
    }
    let (mat, slot) = if let Some(m) = name.strip_suffix("_helmet") {
        (m, ArmorSlot::Head)
    } else if let Some(m) = name.strip_suffix("_chestplate") {
        (m, ArmorSlot::Chest)
    } else if let Some(m) = name.strip_suffix("_leggings") {
        (m, ArmorSlot::Legs)
    } else {
        let m = name.strip_suffix("_boots")?;
        (m, ArmorSlot::Feet)
    };

    // Exact vanilla 26.3 `ArmorMaterials` (boots, legs, chest, helm, toughness, kb_res, sound).
    let (boots, legs, chest, helm, toughness, kb_res, equip_sound) = match mat {
        "leather" => (1.0, 2.0, 3.0, 1.0, 0.0, 0.0, "minecraft:item.armor.equip_leather"),
        "copper" => (1.0, 3.0, 4.0, 2.0, 0.0, 0.0, "minecraft:item.armor.equip_copper"),
        "chainmail" => (1.0, 4.0, 5.0, 2.0, 0.0, 0.0, "minecraft:item.armor.equip_chain"),
        "iron" => (2.0, 5.0, 6.0, 2.0, 0.0, 0.0, "minecraft:item.armor.equip_iron"),
        "golden" => (1.0, 3.0, 5.0, 2.0, 0.0, 0.0, "minecraft:item.armor.equip_gold"),
        "diamond" => (3.0, 6.0, 8.0, 3.0, 2.0, 0.0, "minecraft:item.armor.equip_diamond"),
        "netherite" => (3.0, 6.0, 8.0, 3.0, 3.0, 0.1, "minecraft:item.armor.equip_netherite"),
        _ => return None,
    };

    let defense = match slot {
        ArmorSlot::Head => helm,
        ArmorSlot::Chest => chest,
        ArmorSlot::Legs => legs,
        ArmorSlot::Feet => boots,
    };
    Some(ArmorStats {
        slot,
        defense,
        toughness,
        knockback_resistance: kb_res,
        equip_sound,
    })
}

/// Resolve vanilla 26.3 melee weapon damage, attack speed, and hit durability cost.
pub fn weapon_stats(item: Option<Item>) -> WeaponStats {
    let Some(item) = item else {
        return WeaponStats::UNARMED;
    };
    let name = item.name().strip_prefix("minecraft:").unwrap_or(item.name());
    if name == "trident" {
        return WeaponStats {
            attack_damage: 9.0,
            attack_speed: 1.1,
            durability_cost: 1,
        };
    }
    if name == "mace" {
        return WeaponStats {
            attack_damage: 6.0,
            attack_speed: 0.6,
            durability_cost: 1,
        };
    }

    let tier_bonus = |mat: &str| -> Option<f32> {
        match mat {
            "wooden" | "golden" => Some(0.0),
            "stone" | "copper" => Some(1.0),
            "iron" => Some(2.0),
            "diamond" => Some(3.0),
            "netherite" => Some(4.0),
            _ => None,
        }
    };

    if let Some(mat) = name.strip_suffix("_sword")
        && let Some(bonus) = tier_bonus(mat)
    {
        return WeaponStats {
            attack_damage: 4.0 + bonus,
            attack_speed: 1.6,
            durability_cost: 1,
        };
    }
    if let Some(mat) = name.strip_suffix("_axe") {
        let stats = match mat {
            "wooden" => Some((7.0, 0.8)),
            "golden" => Some((7.0, 1.0)),
            "stone" | "copper" => Some((9.0, 0.8)),
            "iron" => Some((9.0, 0.9)),
            "diamond" => Some((9.0, 1.0)),
            "netherite" => Some((10.0, 1.0)),
            _ => None,
        };
        if let Some((attack_damage, attack_speed)) = stats {
            return WeaponStats {
                attack_damage,
                attack_speed,
                durability_cost: 2,
            };
        }
    }
    if let Some(mat) = name.strip_suffix("_pickaxe")
        && let Some(bonus) = tier_bonus(mat)
    {
        return WeaponStats {
            attack_damage: 2.0 + bonus,
            attack_speed: 1.2,
            durability_cost: 2,
        };
    }
    if let Some(mat) = name.strip_suffix("_shovel")
        && let Some(bonus) = tier_bonus(mat)
    {
        return WeaponStats {
            attack_damage: 2.5 + bonus,
            attack_speed: 1.0,
            durability_cost: 2,
        };
    }
    if let Some(mat) = name.strip_suffix("_hoe") {
        let speed = match mat {
            "wooden" | "golden" => Some(1.0),
            "stone" | "copper" => Some(2.0),
            "iron" => Some(3.0),
            "diamond" | "netherite" => Some(4.0),
            _ => None,
        };
        if let Some(attack_speed) = speed {
            return WeaponStats {
                attack_damage: 1.0,
                attack_speed,
                durability_cost: 2,
            };
        }
    }

    WeaponStats::UNARMED
}

/// Vanilla `Player.getAttackStrengthScale(0.5F)`: attack cooldown progress in `0.0..=1.0`.
pub fn attack_strength_scale(ticks_since_attack: u64, attack_speed: f32) -> f32 {
    let period = 20.0 / attack_speed.max(0.1);
    ((ticks_since_attack as f32 + 0.5) / period).clamp(0.0, 1.0)
}

/// Vanilla `Player.baseDamageScaleFactor()`: `base * (0.2 + scale^2 * 0.8)`.
pub fn scale_attack_damage(base_damage: f32, scale: f32) -> f32 {
    let s = scale.clamp(0.0, 1.0);
    base_damage * (0.2 + s * s * 0.8)
}

/// Exact vanilla `CombatRules.getDamageAfterAbsorb`.
pub fn damage_after_armor(damage: f32, total_armor: f32, armor_toughness: f32) -> f32 {
    if damage <= 0.0 || total_armor <= 0.0 {
        return damage.max(0.0);
    }
    let toughness = 2.0 + armor_toughness / 4.0;
    let real_armor = (total_armor - damage / toughness).clamp(total_armor * 0.2, 20.0);
    let armor_fraction = real_armor / 25.0;
    damage * (1.0 - armor_fraction)
}

/// Exact vanilla `LivingEntity.doHurtEquipment`: `max(1, floor(damage / 4))`.
pub fn armor_durability_damage(raw_damage: f32) -> u32 {
    if raw_damage <= 0.0 {
        0
    } else {
        (raw_damage / 4.0).floor().max(1.0) as u32
    }
}

/// Exact vanilla `LivingEntity.knockback` velocity impulse.
/// `(xd, zd)` points from victim toward attacker (velocity is applied in `-xd, -zd`).
pub fn knockback_velocity(
    current_vel: [f64; 3],
    on_ground: bool,
    power: f64,
    mut xd: f64,
    mut zd: f64,
    kb_resistance: f64,
) -> [f64; 3] {
    let effective = power * (1.0 - kb_resistance.clamp(0.0, 1.0));
    if effective <= 0.0 {
        return current_vel;
    }
    let len_sq = xd * xd + zd * zd;
    if len_sq < 1.0e-5 {
        xd = 0.01;
        zd = 0.0;
    }
    let inv = 1.0 / (xd * xd + zd * zd).sqrt();
    let nx = xd * inv * effective;
    let nz = zd * inv * effective;
    [
        current_vel[0] * 0.5 - nx,
        if on_ground {
            (current_vel[1] * 0.5 + effective).min(0.4)
        } else {
            current_vel[1]
        },
        current_vel[2] * 0.5 - nz,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combat_rules_armor_absorption_matches_vanilla_26_3() {
        // Full iron armor (15 defense, 0 toughness) against 6.0 damage:
        // realArmor = clamp(15 - 6/2, 3, 20) = 12 => 12/25 = 48% reduction => 3.12 dmg.
        let dmg = damage_after_armor(6.0, 15.0, 0.0);
        assert!((dmg - 3.12).abs() < 1e-4, "got {dmg}");

        // Full diamond armor (20 defense, 8 toughness) against 20.0 damage:
        // toughness = 2 + 8/4 = 4, realArmor = clamp(20 - 5, 4, 20) = 15 => 60% reduction => 8.0 dmg.
        let dmg = damage_after_armor(20.0, 20.0, 8.0);
        assert!((dmg - 8.0).abs() < 1e-4, "got {dmg}");

        // Copper armor (new in 26.3): 1+3+4+2 = 10 defense.
        let copper_chest = armor_stats(Item::by_name("copper_chestplate").unwrap()).unwrap();
        assert_eq!(copper_chest.slot, ArmorSlot::Chest);
        assert_eq!(copper_chest.defense, 4.0);

        // Durability damage: floor(damage / 4).max(1).
        assert_eq!(armor_durability_damage(2.0), 1);
        assert_eq!(armor_durability_damage(12.0), 3);

        // Sword cooldown: iron sword (speed 1.6 -> period 12.5 ticks).
        assert!((attack_strength_scale(12, 1.6) - 1.0).abs() < 1e-4);
        assert!(attack_strength_scale(2, 1.6) < 0.3);
    }
}
