//! Survival block-breaking timing, tool harvesting and enchantment calculations (Step 7).

use crate::core::{BlockPos, GameplayTables};

use super::ItemStack;

/// Active survival mining session stored in `PlayerData`.
#[derive(Debug, Clone, PartialEq)]
pub struct MiningSession {
    pub pos: BlockPos,
    pub start_tick: u64,
    /// Most recently computed per-tick destroy progress.
    pub delta: f32,
    /// Cumulative destroy progress accumulated across ticks (`0.0..=1.0`).
    pub accumulated: f32,
    /// Vanilla `hasDelayedDestroy`: `STOP_DESTROY_BLOCK` arrived slightly early, so
    /// `tick_player_mining` finishes breaking the block once `accumulated >= 1.0`.
    pub delayed_destroy: bool,
    /// Tick when `delayed_destroy` was armed (caps delayed completion window).
    pub delayed_start_tick: u64,
    pub last_stage: u8,
    pub block_state: u32,
}

/// Result of a per-tick destroy-progress calculation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DestroyProgress {
    pub delta_per_tick: f32,
    pub can_harvest: bool,
    pub speed: f32,
}

/// Vanilla-style destroy progress (`Player.getDestroyProgress`) for one tick.
///
/// `destroy_speed`: block hardness (`-1.0` = unbreakable), `block_name` used for tool rules,
/// `on_ground` and `underwater` apply the vanilla 0.2x penalties.
#[allow(clippy::too_many_arguments)]
pub fn calc_destroy_progress(
    state_id: u32,
    block_name: &str,
    tool: &ItemStack,
    on_ground: bool,
    underwater: bool,
    has_aqua_affinity: bool,
    haste_level: u8,
    fatigue_level: u8,
) -> DestroyProgress {
    let tables = GameplayTables::global();
    let destroy_speed = tables.block_destroy_speed(state_id);
    if destroy_speed < 0.0 {
        return DestroyProgress {
            delta_per_tick: 0.0,
            can_harvest: false,
            speed: 0.0,
        };
    }

    let item_id = if tool.is_empty() { 0 } else { tool.item_id };
    let can_harvest = if tables.block_requires_correct_tool(state_id) {
        !tool.is_empty() && tables.correct_for_drops(item_id, block_name)
    } else {
        true
    };

    // Zero-hardness blocks (torches, redstone dust, repeaters, grass, crops, flowers, TNT)
    // break instantaneously in a single tick in survival mode.
    if destroy_speed == 0.0 {
        return DestroyProgress {
            delta_per_tick: 1.0,
            can_harvest,
            speed: 1.0,
        };
    }

    let mut speed = if tool.is_empty() {
        1.0
    } else {
        tables.mining_speed(item_id, block_name)
    };

    // Efficiency enchantment: level^2 + 1 only when base tool speed > 1.0.
    if speed > 1.0
        && let Some(level) = enchantment_level(tool, "minecraft:efficiency")
        && level > 0
    {
        speed += f32::from(level) * f32::from(level) + 1.0;
    }

    // Haste and Mining Fatigue apply regardless of tool match (including bare hand).
    if haste_level > 0 {
        speed *= 1.0 + 0.2 * f32::from(haste_level);
    }
    if fatigue_level > 0 {
        let factor = match fatigue_level {
            1 => 0.3,
            2 => 0.09,
            3 => 0.0027,
            _ => 0.00081,
        };
        speed *= factor;
    }

    if !on_ground {
        speed *= 0.2;
    }
    if underwater && !has_aqua_affinity {
        speed *= 0.2;
    }

    let divisor = if can_harvest { 30.0 } else { 100.0 };
    let delta_per_tick = speed / destroy_speed / divisor;
    DestroyProgress {
        delta_per_tick,
        can_harvest,
        speed,
    }
}

pub fn enchantment_level(tool: &ItemStack, name: &str) -> Option<u8> {
    if tool.is_empty() {
        return None;
    }
    let id = GameplayTables::global().enchantment_id(name)? as u16;
    tool.components
        .enchantments
        .iter()
        .find(|(ench_id, _)| *ench_id == id)
        .map(|(_, level)| *level)
}

/// Whether the tool can harvest `state_id`/`block_name` for drops.
pub fn can_harvest_block(state_id: u32, block_name: &str, tool: &ItemStack) -> bool {
    let tables = GameplayTables::global();
    if !tables.block_requires_correct_tool(state_id) {
        return true;
    }
    !tool.is_empty() && tables.correct_for_drops(tool.item_id, block_name)
}

/// Progress percentage (0.0..=1.0) at `elapsed_ticks` for a session.
pub fn session_progress(session: &MiningSession, current_tick: u64) -> f32 {
    if session.accumulated > 0.0 {
        return session.accumulated.clamp(0.0, 1.0);
    }
    let elapsed = current_tick.saturating_sub(session.start_tick) + 1;
    (session.delta * elapsed as f32).clamp(0.0, 1.0)
}

/// Crack stage `0..=9` from progress.
pub fn crack_stage(progress: f32) -> u8 {
    ((progress * 10.0).floor() as i32).clamp(0, 9) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::GameRegistries;

    #[test]
    fn zero_hardness_breaks_instantly_and_bedrock_never_breaks() {
        let regs = GameRegistries::global();
        let torch = regs.block_state_id("minecraft:torch").unwrap();
        let wire = regs.block_state_id("minecraft:redstone_wire").unwrap();
        let bedrock = regs.block_state_id("minecraft:bedrock").unwrap();

        let p_torch = calc_destroy_progress(
            torch,
            "minecraft:torch",
            &ItemStack::empty(),
            true,
            false,
            false,
            0,
            0,
        );
        assert_eq!(p_torch.delta_per_tick, 1.0);
        assert!(p_torch.can_harvest);

        let p_wire = calc_destroy_progress(
            wire,
            "minecraft:redstone_wire",
            &ItemStack::empty(),
            true,
            false,
            false,
            0,
            0,
        );
        assert_eq!(p_wire.delta_per_tick, 1.0);

        let p_bedrock = calc_destroy_progress(
            bedrock,
            "minecraft:bedrock",
            &ItemStack::from_name("minecraft:diamond_pickaxe", 1).unwrap(),
            true,
            false,
            false,
            2,
            0,
        );
        assert_eq!(p_bedrock.delta_per_tick, 0.0);
    }

    #[test]
    fn haste_and_fatigue_apply_to_bare_hand_mining() {
        let dirt = GameRegistries::global()
            .block_state_id("minecraft:dirt")
            .unwrap();
        let base = calc_destroy_progress(
            dirt,
            "minecraft:dirt",
            &ItemStack::empty(),
            true,
            false,
            false,
            0,
            0,
        );
        let hasted = calc_destroy_progress(
            dirt,
            "minecraft:dirt",
            &ItemStack::empty(),
            true,
            false,
            false,
            2,
            0,
        );
        let fatigued = calc_destroy_progress(
            dirt,
            "minecraft:dirt",
            &ItemStack::empty(),
            true,
            false,
            false,
            0,
            1,
        );
        assert!(hasted.delta_per_tick > base.delta_per_tick * 1.39);
        assert!(fatigued.delta_per_tick < base.delta_per_tick * 0.31);
    }
}
