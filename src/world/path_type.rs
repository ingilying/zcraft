//! Paper `WalkNodeEvaluator` block-state path classes, indexed by global state ID.

use std::sync::OnceLock;

pub mod kind {
    pub const BLOCKED: u8 = 0;
    pub const OPEN: u8 = 1;
    pub const TRAPDOOR: u8 = 4;
    pub const POWDER_SNOW: u8 = 5;
    pub const FENCE: u8 = 7;
    pub const LAVA: u8 = 8;
    pub const WATER: u8 = 9;
    pub const RAIL: u8 = 11;
    pub const FIRE: u8 = 14;
    pub const DAMAGING: u8 = 16;
    pub const DOOR_OPEN: u8 = 17;
    pub const DOOR_WOOD_CLOSED: u8 = 18;
    pub const DOOR_IRON_CLOSED: u8 = 19;
    pub const LEAVES: u8 = 21;
    pub const STICKY_HONEY: u8 = 22;
    pub const DAMAGE_CAUTIOUS: u8 = 24;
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
    }
}
