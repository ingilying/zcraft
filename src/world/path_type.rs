//! Paper `WalkNodeEvaluator` block-state path classes, indexed by global state ID.

use std::sync::OnceLock;

pub mod kind {
    pub const BLOCKED: u8 = 0;
    pub const OPEN: u8 = 1;
    pub const WALKABLE: u8 = 2;
    pub const WALKABLE_DOOR: u8 = 3;
    pub const TRAPDOOR: u8 = 4;
    pub const POWDER_SNOW: u8 = 5;
    pub const ON_TOP_OF_POWDER_SNOW: u8 = 6;
    pub const FENCE: u8 = 7;
    pub const LAVA: u8 = 8;
    pub const WATER: u8 = 9;
    pub const WATER_BORDER: u8 = 10;
    pub const RAIL: u8 = 11;
    pub const UNPASSABLE_RAIL: u8 = 12;
    pub const FIRE_IN_NEIGHBOR: u8 = 13;
    pub const FIRE: u8 = 14;
    pub const DAMAGING_IN_NEIGHBOR: u8 = 15;
    pub const DAMAGING: u8 = 16;
    pub const DOOR_OPEN: u8 = 17;
    pub const DOOR_WOOD_CLOSED: u8 = 18;
    pub const DOOR_IRON_CLOSED: u8 = 19;
    pub const BREACH: u8 = 20;
    pub const LEAVES: u8 = 21;
    pub const STICKY_HONEY: u8 = 22;
    pub const COCOA: u8 = 23;
    pub const DAMAGE_CAUTIOUS: u8 = 24;
    pub const ON_TOP_OF_TRAPDOOR: u8 = 25;
    pub const BIG_MOBS_CLOSE_TO_DANGER: u8 = 26;
}

/// Paper `PathType.getMalus()` default cost table.
pub const fn default_malus(path_type: u8) -> f32 {
    use kind::*;
    match path_type {
        BLOCKED | POWDER_SNOW | FENCE | LAVA | UNPASSABLE_RAIL | DAMAGING | DOOR_WOOD_CLOSED
        | DOOR_IRON_CLOSED | LEAVES => -1.0,
        OPEN
        | WALKABLE
        | WALKABLE_DOOR
        | TRAPDOOR
        | ON_TOP_OF_POWDER_SNOW
        | RAIL
        | DOOR_OPEN
        | COCOA
        | DAMAGE_CAUTIOUS
        | ON_TOP_OF_TRAPDOOR => 0.0,
        BREACH | BIG_MOBS_CLOSE_TO_DANGER => 4.0,
        WATER | WATER_BORDER | FIRE_IN_NEIGHBOR | DAMAGING_IN_NEIGHBOR | STICKY_HONEY => 8.0,
        FIRE => 16.0,
        _ => -1.0,
    }
}

/// Paper `PathNavigation.canCutCorner(PathType)`.
pub const fn can_cut_corner(path_type: u8) -> bool {
    !matches!(
        path_type,
        kind::FIRE_IN_NEIGHBOR | kind::DAMAGING_IN_NEIGHBOR | kind::WALKABLE_DOOR
    )
}

/// Paper `WalkNodeEvaluator.doesBlockHavePartialCollision(PathType)`.
pub const fn has_partial_collision(path_type: u8) -> bool {
    matches!(
        path_type,
        kind::FENCE | kind::DOOR_WOOD_CLOSED | kind::DOOR_IRON_CLOSED
    )
}

pub struct BlockPathTypeTable(Vec<u8>);

impl BlockPathTypeTable {
    pub fn global() -> &'static Self {
        static TABLE: OnceLock<BlockPathTypeTable> = OnceLock::new();
        TABLE.get_or_init(|| {
            Self(
                serde_json::from_str(include_str!("../../assets/generated/block_path_type.json"))
                    .expect("valid Paper path types"),
            )
        })
    }

    pub fn type_id(&self, state: u32) -> u8 {
        self.0.get(state as usize).copied().unwrap_or(kind::BLOCKED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{BlockStateTable, GameRegistries};

    #[test]
    fn paper_path_types_cover_every_state_and_distinguish_doors_and_rails() {
        let table = BlockPathTypeTable::global();
        let regs = GameRegistries::global();
        assert_eq!(table.0.len(), 35_723);
        assert_eq!(table.type_id(0), kind::OPEN);
        let oak = regs.block_state_id("minecraft:oak_door").unwrap();
        let iron = regs.block_state_id("minecraft:iron_door").unwrap();
        let open = BlockStateTable::global()
            .state_id("minecraft:oak_door", &[("open".into(), "true".into())])
            .unwrap();
        assert_eq!(table.type_id(oak), kind::DOOR_WOOD_CLOSED);
        assert_eq!(table.type_id(iron), kind::DOOR_IRON_CLOSED);
        assert_eq!(table.type_id(open), kind::DOOR_OPEN);
        assert_eq!(
            table.type_id(regs.block_state_id("minecraft:rail").unwrap()),
            kind::RAIL
        );
        assert_eq!(
            table.type_id(regs.block_state_id("minecraft:oak_fence").unwrap()),
            kind::FENCE
        );
        assert_eq!(
            table.type_id(regs.block_state_id("minecraft:oak_trapdoor").unwrap()),
            kind::TRAPDOOR
        );
        assert_eq!(
            table.type_id(regs.block_state_id("minecraft:water").unwrap()),
            kind::WATER
        );
        assert_eq!(
            table.type_id(regs.block_state_id("minecraft:fire").unwrap()),
            kind::FIRE
        );
        assert_eq!(default_malus(kind::WALKABLE), 0.0);
        assert_eq!(default_malus(kind::WATER), 8.0);
        assert_eq!(default_malus(kind::FIRE), 16.0);
        assert_eq!(default_malus(kind::BIG_MOBS_CLOSE_TO_DANGER), 4.0);
        assert_eq!(default_malus(kind::BREACH), 4.0);
        assert!(!can_cut_corner(kind::WALKABLE_DOOR));
        assert!(!can_cut_corner(kind::FIRE_IN_NEIGHBOR));
        assert!(can_cut_corner(kind::WALKABLE));
    }
}
