//! Shared contact and fall rules for server and client-driven movement.
use super::calculate_fall_damage;
use crate::core::{BlockStateTable, GameRegistries};
use std::sync::OnceLock;

pub(crate) fn ground_friction(state: u32) -> f64 {
    match GameRegistries::global().block_name_static_from_state(state) {
        Some("minecraft:blue_ice") => 0.989,
        Some("minecraft:ice" | "minecraft:packed_ice" | "minecraft:frosted_ice") => 0.98,
        Some("minecraft:slime_block") => 0.8,
        _ => 0.6,
    }
}

pub(crate) fn track_fall(distance: &mut f64, dy: f64, grounded: bool, reset: bool) -> f32 {
    if reset || dy > 0. {
        *distance = 0.;
    } else {
        *distance -= dy;
    }
    if grounded {
        calculate_fall_damage(std::mem::take(distance))
    } else {
        0.
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Fluid {
    Water(f64),
    Lava(f64),
    Dry,
}
impl Fluid {
    pub(crate) fn water(self) -> bool {
        matches!(self, Self::Water(_))
    }
}

/// Depth above the feet. A covered fluid cell has no air gap at its top.
pub(crate) fn fluid_at(state: u32, y: f64, above: impl FnOnce() -> u32) -> Fluid {
    let water = is_water(state);
    let lava =
        |s| GameRegistries::global().block_name_static_from_state(s) == Some("minecraft:lava");
    if !water && !lava(state) {
        return Fluid::Dry;
    }
    let next = above();
    let covered = if water { is_water(next) } else { lava(next) };
    let level = BlockStateTable::global()
        .properties(state)
        .iter()
        .find(|(k, _)| k == "level")
        .and_then(|(_, v)| v.parse::<u32>().ok())
        .unwrap_or(0);
    let depth = if level >= 8 { 8 } else { 8 - level };
    let height = if covered { 1. } else { f64::from(depth) / 9. };
    let depth = height - (y - y.floor());
    if depth <= 0. {
        Fluid::Dry
    } else if water {
        Fluid::Water(depth)
    } else {
        Fluid::Lava(depth)
    }
}

pub(crate) fn is_water(state: u32) -> bool {
    static WATER_STATES: OnceLock<Vec<bool>> = OnceLock::new();
    let table = WATER_STATES.get_or_init(|| {
        let regs = GameRegistries::global();
        let props = BlockStateTable::global();
        let mut flags = vec![false; regs.total_block_states() as usize];
        for name in [
            "minecraft:water",
            "minecraft:bubble_column",
            "minecraft:kelp",
            "minecraft:kelp_plant",
            "minecraft:seagrass",
            "minecraft:tall_seagrass",
        ] {
            if let Some((start, count, _)) = regs.block_state_range(name) {
                flags[start as usize..(start + count) as usize].fill(true);
            }
        }
        for (id, flag) in flags.iter_mut().enumerate() {
            if !*flag && props.has_property(id as u32, "waterlogged", "true") {
                *flag = true;
            }
        }
        flags
    });
    table.get(state as usize).copied().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn contact_properties_match_paper() {
        let id = |name| GameRegistries::global().block_state_id(name).unwrap();
        assert_eq!(ground_friction(id("minecraft:ice")), 0.98);
        assert_eq!(ground_friction(id("minecraft:blue_ice")), 0.989);
        assert_eq!(ground_friction(id("minecraft:slime_block")), 0.8);
        assert_eq!(ground_friction(id("minecraft:stone")), 0.6);
        assert!(fluid_at(id("minecraft:water"), -47.5, || 0).water());
        assert!(!fluid_at(id("minecraft:water"), -47.01, || 0).water());
        assert!(fluid_at(id("minecraft:water"), -47.01, || id("minecraft:water")).water());
        assert!(matches!(
            fluid_at(id("minecraft:lava"), 0., || 0),
            Fluid::Lava(_)
        ));
        let mut distance = 6.;
        assert_eq!(track_fall(&mut distance, -1., true, true), 0.);
        assert_eq!(distance, 0.);
        assert_eq!(track_fall(&mut distance, -7., true, false), 4.);
        assert_eq!(track_fall(&mut distance, 0., true, false), 0.);
    }
}
