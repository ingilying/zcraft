//! Hunger exhaustion, natural regeneration and starvation cycles (Phase 5 Step 9).
//!
//! Mirrors `net.minecraft.world.food.FoodData` and `FoodConstants`: exhaustion is only
//! accumulated when it is caused, and `FoodData.tick` applies at most one drop per tick.

use super::LivingStats;

pub const MAX_FOOD: i32 = 20;
pub const MAX_SATURATION: f32 = 20.0;
pub const START_SATURATION: f32 = 5.0;
/// `FoodConstants.EXHAUSTION_DROP`: exhaustion spent per saturation/food point.
pub const EXHAUSTION_THRESHOLD: f32 = 4.0;
/// `FoodData.addExhaustion` clamps the accumulated level to this value.
pub const MAX_EXHAUSTION: f32 = 40.0;
/// `FoodConstants.HEALTH_TICK_COUNT` (unsaturated regen and starvation rate).
pub const REGEN_INTERVAL: u32 = 80;
/// `FoodConstants.HEALTH_TICK_COUNT_SATURATED`.
pub const SATURATED_REGEN_INTERVAL: u32 = 10;
/// `FoodConstants.HEAL_LEVEL`: minimum food level for natural regeneration.
pub const HEAL_LEVEL: i32 = 18;
/// `FoodConstants.SPRINT_LEVEL`: sprinting needs more food than this.
pub const SPRINT_LEVEL: i32 = 6;
pub const EXHAUSTION_HEAL: f32 = 6.0;
pub const EXHAUSTION_JUMP: f32 = 0.05;
pub const EXHAUSTION_SPRINT_JUMP: f32 = 0.2;
pub const EXHAUSTION_MINE: f32 = 0.005;
pub const EXHAUSTION_ATTACK: f32 = 0.1;
pub const EXHAUSTION_SPRINT: f32 = 0.1;
pub const EXHAUSTION_SWIM: f32 = 0.01;
/// `HungerMobEffect` drains this much per amplifier level every tick.
pub const EXHAUSTION_HUNGER_EFFECT: f32 = 0.005;

/// Vanilla difficulty IDs (`LevelData.difficulty`).
pub const DIFFICULTY_PEACEFUL: u8 = 0;
pub const DIFFICULTY_EASY: u8 = 1;
pub const DIFFICULTY_NORMAL: u8 = 2;
pub const DIFFICULTY_HARD: u8 = 3;

/// `FoodData.addExhaustion`: accumulates only, drops happen once per food tick.
pub fn add_exhaustion(living: &mut LivingStats, amount: f32) {
    living.exhaustion = (living.exhaustion + amount.max(0.0)).min(MAX_EXHAUSTION);
}

/// Applies food nutrition and saturation from eating one item (`FoodData.eat`).
pub fn eat_food(living: &mut LivingStats, nutrition: u8, saturation: f32) {
    living.food = (living.food + i32::from(nutrition)).clamp(0, MAX_FOOD);
    living.saturation = (living.saturation + saturation).clamp(0.0, living.food as f32);
}

/// Exhaustion half of `FoodData.tick`: at most one drop per call. Saturation is spent
/// first; food only drops outside peaceful. Returns true when food or saturation changed.
pub fn tick_exhaustion(living: &mut LivingStats, difficulty: u8) -> bool {
    if living.exhaustion <= EXHAUSTION_THRESHOLD {
        return false;
    }
    living.exhaustion -= EXHAUSTION_THRESHOLD;
    if living.saturation > 0.0 {
        living.saturation = (living.saturation - 1.0).max(0.0);
        true
    } else if difficulty != DIFFICULTY_PEACEFUL {
        living.food = (living.food - 1).max(0);
        true
    } else {
        false
    }
}

/// Natural regeneration half of `FoodData.tick`. Saturated regen (`food == 20` with
/// saturation left) heals and exhausts only what saturation remains; otherwise a full
/// food bar heals one point every `REGEN_INTERVAL` ticks. Returns true on a heal.
pub fn tick_regen(living: &mut LivingStats, timer: &mut u32) -> bool {
    let hurt = !living.dead && living.health < living.max_health;
    if living.saturation > 0.0 && hurt && living.food >= MAX_FOOD {
        *timer = timer.saturating_add(1);
        if *timer >= SATURATED_REGEN_INTERVAL {
            let spent = living.saturation.min(EXHAUSTION_HEAL);
            living.health = (living.health + spent / EXHAUSTION_HEAL).min(living.max_health);
            add_exhaustion(living, spent);
            *timer = 0;
            return true;
        }
    } else if living.food >= HEAL_LEVEL && hurt {
        *timer = timer.saturating_add(1);
        if *timer >= REGEN_INTERVAL {
            living.health = (living.health + 1.0).min(living.max_health);
            add_exhaustion(living, EXHAUSTION_HEAL);
            *timer = 0;
            return true;
        }
    } else {
        *timer = 0;
    }
    false
}

/// Starvation half of `FoodData.tick`. Damage is gated by difficulty: hard always hurts,
/// normal stops at one health point, easy and peaceful stop at ten.
pub fn tick_starvation(living: &LivingStats, timer: &mut u32, difficulty: u8) -> bool {
    if living.food > 0 {
        *timer = 0;
        return false;
    }
    *timer = timer.saturating_add(1);
    if *timer < REGEN_INTERVAL {
        return false;
    }
    *timer = 0;
    living.health > 10.0
        || difficulty == DIFFICULTY_HARD
        || (living.health > 1.0 && difficulty == DIFFICULTY_NORMAL)
}

/// `ServerPlayer.tickRegeneration` on peaceful: one health and one saturation per call.
pub fn tick_peaceful_regen(living: &mut LivingStats) -> bool {
    let mut changed = false;
    if !living.dead && living.health < living.max_health {
        living.health = (living.health + 1.0).min(living.max_health);
        changed = true;
    }
    if living.saturation < MAX_SATURATION {
        living.saturation += 1.0;
        changed = true;
    }
    changed
}
