//! MobEffect status effects (Phase 5 Step 10).

use crate::core::GameplayTables;

/// Active status effect instance stored on a living entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveEffect {
    pub effect_id: u32,
    pub amplifier: i32,
    pub duration: i32,
    /// bit 0 ambient, bit 1 visible, bit 2 show icon.
    pub flags: u8,
}

impl ActiveEffect {
    pub fn new(effect_id: u32, duration: i32, amplifier: i32) -> Self {
        Self {
            effect_id,
            amplifier,
            duration,
            flags: 0x02 | 0x04,
        }
    }

    pub fn from_name(name: &str, duration: i32, amplifier: i32) -> Option<Self> {
        let id = GameplayTables::global().mob_effect_id(name)?;
        Some(Self::new(id, duration, amplifier))
    }

    /// Vanilla potion/effect duration tick update.
    pub fn tick(&mut self) -> bool {
        if self.duration > 0 {
            self.duration -= 1;
        }
        self.duration > 0
    }
}

pub fn effect_amplifier(effects: &[ActiveEffect], name: &str) -> Option<i32> {
    let id = GameplayTables::global().mob_effect_id(name)?;
    effects
        .iter()
        .find(|effect| effect.effect_id == id && effect.duration != 0)
        .map(|effect| effect.amplifier)
}

pub fn has_effect(effects: &[ActiveEffect], name: &str) -> bool {
    effect_amplifier(effects, name).is_some()
}
