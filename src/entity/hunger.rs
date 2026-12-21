//! Hunger exhaustion, natural regeneration and starvation cycles (Phase 5 Step 9).

use super::LivingStats;

pub const MAX_FOOD: i32 = 20;
pub const EXHAUSTION_THRESHOLD: f32 = 4.0;

/// Adds exhaustion and returns true when 4.0 threshold crossed (consumed 1 saturation/food).
pub fn add_exhaustion(living: &mut LivingStats, amount: f32) -> bool {
    living.exhaustion += amount.max(0.0);
    if living.exhaustion >= EXHAUSTION_THRESHOLD {
        living.exhaustion -= EXHAUSTION_THRESHOLD;
        if living.saturation > 0.0 {
            living.saturation = (living.saturation - 1.0).max(0.0);
        } else {
            living.food = (living.food - 1).max(0);
        }
        true
    } else {
        false
    }
}

/// Applies food nutrition and saturation from eating one item.
pub fn eat_food(living: &mut LivingStats, nutrition: u8, saturation: f32) {
    living.food = (living.food + i32::from(nutrition)).min(MAX_FOOD);
    living.saturation = (living.saturation + saturation).min(living.food as f32);
}

/// Natural regeneration interval in ticks for the current food/saturation state.
pub fn regen_interval(food: i32, saturation: f32) -> Option<u32> {
    if food >= 18 {
        if food == 20 && saturation > 0.0 {
            Some(10)
        } else {
            Some(80)
        }
    } else {
        None
    }
}

/// Returns true when starvation should damage the player this tick.
pub fn should_starve(living: &LivingStats, starve_timer: &mut u32) -> bool {
    if living.food > 0 {
        *starve_timer = 0;
        return false;
    }
    *starve_timer += 1;
    if *starve_timer >= 80 {
        *starve_timer = 0;
        true
    } else {
        false
    }
}
