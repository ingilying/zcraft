//! Paper-style Anti-Xray chunk packet obfuscation (`io.papermc.paper.antixray`).
//!
//! Hidden blocks (ores, chests, ...) are replaced in outgoing chunk packets only; world state is
//! never modified. A hidden block stays visible when any of its six neighbours is not solid
//! (i.e. it is exposed to air), matching Paper's exposure rule with `canOcclude &&
//! !useShapeForLightOcclusion` as the "solid" test. Real block states are re-sent for nearby
//! hidden blocks whenever a block next to them is removed.

use serde::{Deserialize, Serialize};

use crate::core::{BlockPos, GameRegistries};

use super::light::{BlockLightTable, BlockRegion};
use super::palette::PalettedContainer;

/// Paper-style Anti-Xray engine mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AntiXrayMode {
    #[default]
    Off,
    Hide,
    Obfuscate,
}

/// Paper-style Anti-Xray configuration (`io.papermc.paper.antixray`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AntiXrayConfig {
    pub enabled: bool,
    pub mode: AntiXrayMode,
    /// Highest Y that is still obfuscated (rounded down to a section boundary, like Paper).
    pub max_y: i32,
    /// Radius around a removed block for which hidden blocks are revealed (`0` disables reveal).
    pub update_radius: i32,
    pub hidden_blocks: Vec<String>,
    pub replacement_blocks: Vec<String>,
}

impl Default for AntiXrayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: AntiXrayMode::Hide,
            max_y: 64,
            update_radius: 2,
            hidden_blocks: [
                "copper_ore",
                "deepslate_copper_ore",
                "raw_copper_block",
                "gold_ore",
                "deepslate_gold_ore",
                "iron_ore",
                "deepslate_iron_ore",
                "raw_iron_block",
                "coal_ore",
                "deepslate_coal_ore",
                "lapis_ore",
                "deepslate_lapis_ore",
                "mossy_cobblestone",
                "obsidian",
                "chest",
                "diamond_ore",
                "deepslate_diamond_ore",
                "redstone_ore",
                "deepslate_redstone_ore",
                "clay",
                "emerald_ore",
                "deepslate_emerald_ore",
                "ender_chest",
            ]
            .iter()
            .map(|name| format!("minecraft:{name}"))
            .collect(),
            replacement_blocks: [
                "minecraft:stone",
                "minecraft:oak_planks",
                "minecraft:deepslate",
            ]
            .iter()
            .map(|name| (*name).to_owned())
            .collect(),
        }
    }
}

/// Hidden blocks carrying block entities are never used as fake ores in `Obfuscate` mode
/// (Paper skips `EntityBlock`s when building its preset states).
const NON_OBFUSCATABLE_HIDDEN: [&str; 2] = ["minecraft:chest", "minecraft:ender_chest"];

/// Blocks Paper treats as non-solid for exposure checks even though they occlude.
const NON_SOLID_EXCEPTIONS: [&str; 5] = [
    "minecraft:spawner",
    "minecraft:barrier",
    "minecraft:shulker_box",
    "minecraft:slime_block",
    "minecraft:mangrove_roots",
];

/// `updateRadius >= 2` reveal offsets (Paper `ChunkPacketBlockControllerAntiXray.updateNearbyBlocks`).
const REVEAL_OFFSETS_RADIUS_2: [(i32, i32, i32); 24] = [
    (-1, 0, 0),
    (-2, 0, 0),
    (-1, -1, 0),
    (-1, 1, 0),
    (-1, 0, -1),
    (-1, 0, 1),
    (1, 0, 0),
    (2, 0, 0),
    (1, -1, 0),
    (1, 1, 0),
    (1, 0, -1),
    (1, 0, 1),
    (0, -1, 0),
    (0, -2, 0),
    (0, -1, -1),
    (0, -1, 1),
    (0, 1, 0),
    (0, 2, 0),
    (0, 1, -1),
    (0, 1, 1),
    (0, 0, -1),
    (0, 0, -2),
    (0, 0, 1),
    (0, 0, 2),
];

const REVEAL_OFFSETS_RADIUS_1: [(i32, i32, i32); 6] = [
    (-1, 0, 0),
    (1, 0, 0),
    (0, -1, 0),
    (0, 1, 0),
    (0, 0, -1),
    (0, 0, 1),
];

/// Dimension environment selecting the `Hide` replacement block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Environment {
    Overworld,
    Nether,
    End,
}

/// Resolved per-dimension Anti-Xray engine with precomputed per-state lookup tables.
#[derive(Debug)]
pub struct AntiXrayEngine {
    enabled: bool,
    mode: AntiXrayMode,
    /// Sections whose bottom Y is below this value are obfuscated (`max_y` floored to 16).
    max_block_height: i32,
    update_radius: i32,
    environment: Environment,
    obfuscate: Vec<bool>,
    solid: Vec<bool>,
    /// Fake-ore states used by `Obfuscate` mode.
    preset: Vec<u32>,
    stone: u32,
    deepslate: u32,
    netherrack: u32,
    end_stone: u32,
}

impl AntiXrayEngine {
    /// Builds an engine for `dimension_id` (e.g. `"minecraft:the_nether"`).
    pub fn new(config: &AntiXrayConfig, dimension_id: &str) -> Self {
        let registries = GameRegistries::global();
        let table = BlockLightTable::global();
        let total = registries.total_block_states() as usize;

        let mut obfuscate = vec![false; total];
        let mut solid: Vec<bool> = (0..total as u32).map(|s| table.is_solid(s)).collect();
        for name in NON_SOLID_EXCEPTIONS {
            if let Some((first, count, _)) = registries.block_state_range(name) {
                for state in first..first + count {
                    if let Some(slot) = solid.get_mut(state as usize) {
                        *slot = false;
                    }
                }
            }
        }

        let mut mark = |names: &[String]| {
            for name in names {
                if let Some((first, count, _)) = registries.block_state_range(name) {
                    for state in first..first + count {
                        if let Some(slot) = obfuscate.get_mut(state as usize) {
                            *slot = true;
                        }
                    }
                }
            }
        };

        let mut preset = Vec::new();
        match config.mode {
            AntiXrayMode::Off => {}
            AntiXrayMode::Hide => mark(&config.hidden_blocks),
            AntiXrayMode::Obfuscate => {
                mark(&config.replacement_blocks);
                for name in &config.hidden_blocks {
                    if NON_OBFUSCATABLE_HIDDEN.contains(&name.as_str()) {
                        continue;
                    }
                    let Some((first, count, default)) = registries.block_state_range(name) else {
                        continue;
                    };
                    for state in first..first + count {
                        if let Some(slot) = obfuscate.get_mut(state as usize) {
                            *slot = true;
                        }
                    }
                    preset.push(default);
                }
            }
        }

        let state_or =
            |name: &str, fallback: u32| registries.block_state_id(name).unwrap_or(fallback);
        let stone = state_or("minecraft:stone", 0);

        Self {
            enabled: config.enabled,
            mode: config.mode,
            max_block_height: config.max_y >> 4 << 4,
            update_radius: config.update_radius,
            environment: if dimension_id.contains("the_nether") {
                Environment::Nether
            } else if dimension_id.contains("the_end") {
                Environment::End
            } else {
                Environment::Overworld
            },
            obfuscate,
            solid,
            preset,
            stone,
            deepslate: state_or("minecraft:deepslate", stone),
            netherrack: state_or("minecraft:netherrack", stone),
            end_stone: state_or("minecraft:end_stone", stone),
        }
    }

    /// Whether chunk packets must be obfuscated at all.
    pub fn is_enabled(&self) -> bool {
        self.enabled && self.mode != AntiXrayMode::Off && self.obfuscate.iter().any(|&v| v)
    }

    /// Whether a block state is replaced in outgoing chunk packets.
    pub fn is_obfuscated(&self, state_id: u32) -> bool {
        self.obfuscate
            .get(state_id as usize)
            .copied()
            .unwrap_or(false)
    }

    /// Whether a block state counts as a solid neighbour. Positions outside the sampled region
    /// and cells of chunks that are not loaded count as solid, so hidden blocks on chunk
    /// borders stay hidden until their neighbour is actually known.
    fn is_solid_at(&self, region: &BlockRegion, x: i32, y: i32, z: i32) -> bool {
        if !region.contains(x, y, z) || !region.chunk_loaded(x, z) {
            return true;
        }
        let state = region.state(x, y, z);
        self.solid.get(state as usize).copied().unwrap_or(true)
    }

    /// Whether a hidden block at `(x, y, z)` touches a non-solid block and must stay visible.
    fn is_exposed(&self, region: &BlockRegion, x: i32, y: i32, z: i32) -> bool {
        !self.is_solid_at(region, x - 1, y, z)
            || !self.is_solid_at(region, x + 1, y, z)
            || !self.is_solid_at(region, x, y - 1, z)
            || !self.is_solid_at(region, x, y + 1, z)
            || !self.is_solid_at(region, x, y, z - 1)
            || !self.is_solid_at(region, x, y, z + 1)
    }

    /// Replacement state for a hidden block in the section starting at `section_bottom_y`.
    fn replacement(&self, section_bottom_y: i32, x: i32, y: i32, z: i32) -> u32 {
        match self.mode {
            AntiXrayMode::Obfuscate if !self.preset.is_empty() => {
                let hash = super::noise::coord_hash(0, x, y, z);
                self.preset[(hash % self.preset.len() as u64) as usize]
            }
            _ => match self.environment {
                Environment::Nether => self.netherrack,
                Environment::End => self.end_stone,
                Environment::Overworld => {
                    if section_bottom_y < 0 {
                        self.deepslate
                    } else {
                        self.stone
                    }
                }
            },
        }
    }

    /// Returns an obfuscated copy of `blocks` for the section whose `(0, 0, 0)` corner is at
    /// world position `(origin_x, section_bottom_y, origin_z)`, or `None` when the engine is
    /// disabled, the section is above `max_y`, or nothing needs replacing.
    pub fn obfuscate_section(
        &self,
        blocks: &PalettedContainer,
        region: &BlockRegion,
        origin_x: i32,
        section_bottom_y: i32,
        origin_z: i32,
    ) -> Option<PalettedContainer> {
        if !self.is_enabled() || section_bottom_y >= self.max_block_height {
            return None;
        }
        if let Some(single) = blocks.single_value()
            && !self.is_obfuscated(single)
        {
            return None;
        }

        let mut out = blocks.clone();
        let mut changed = false;
        for ly in 0..16usize {
            for lz in 0..16usize {
                for lx in 0..16usize {
                    let index = (ly << 8) | (lz << 4) | lx;
                    let state = blocks.get(index);
                    if !self.is_obfuscated(state) {
                        continue;
                    }
                    let (x, y, z) = (
                        origin_x + lx as i32,
                        section_bottom_y + ly as i32,
                        origin_z + lz as i32,
                    );
                    if self.is_exposed(region, x, y, z) {
                        continue;
                    }
                    out.set(index, self.replacement(section_bottom_y, x, y, z));
                    changed = true;
                }
            }
        }

        changed.then_some(out)
    }

    /// Whether removing `old_state` in favour of `new_state` at `pos` must reveal nearby
    /// hidden blocks (Paper: solid -> non-solid below `maxBlockHeightUpdatePosition`).
    pub fn should_reveal(&self, old_state: u32, new_state: u32, pos: BlockPos) -> bool {
        if !self.is_enabled() || self.update_radius <= 0 {
            return false;
        }
        let max_update_position = self.max_block_height + self.update_radius - 1;
        let solid = |s: u32| self.solid.get(s as usize).copied().unwrap_or(true);
        solid(old_state) && !solid(new_state) && pos.y <= max_update_position
    }

    /// Positions whose real block state is re-sent after a reveal-triggering block change.
    pub fn reveal_positions(&self, pos: BlockPos) -> Vec<BlockPos> {
        let offsets: &[(i32, i32, i32)] = if self.update_radius >= 2 {
            &REVEAL_OFFSETS_RADIUS_2
        } else if self.update_radius == 1 {
            &REVEAL_OFFSETS_RADIUS_1
        } else {
            &[]
        };
        offsets
            .iter()
            .map(|&(dx, dy, dz)| BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ChunkPos;
    use crate::world::chunk::Chunk;
    use crate::world::generator::{ChunkGenerator, SuperflatGenerator};

    fn state(name: &str) -> u32 {
        GameRegistries::global()
            .block_state_id(name)
            .unwrap_or_else(|| panic!("missing block {name}"))
    }

    /// Section-local index of the buried block at local `(8, 0, 8)`.
    const BURIED_INDEX: usize = (8 << 4) | 8;

    fn engine(config: AntiXrayConfig) -> AntiXrayEngine {
        AntiXrayEngine::new(&config, "minecraft:overworld")
    }

    /// Solid stone cube around `(8, -48, 8)` with `block` at its centre.
    fn chunk_with_buried(block: u32) -> Chunk {
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        let stone = state("minecraft:stone");
        for y in -49..=-47 {
            for z in 7..10 {
                for x in 7..10 {
                    chunk.set_block(x, y, z, stone);
                }
            }
        }
        chunk.set_block(8, -48, 8, block);
        chunk
    }

    fn region_of(chunk: &Chunk) -> BlockRegion {
        let mut region = BlockRegion::new(
            chunk.pos().x * 16,
            chunk.min_y(),
            chunk.pos().z * 16,
            16,
            chunk.sections().len() * 16,
            16,
        );
        region.copy_chunk(chunk);
        region
    }

    #[test]
    fn default_config_matches_paper_defaults() {
        let cfg = AntiXrayConfig::default();
        assert!(!cfg.enabled);
        assert_eq!(cfg.mode, AntiXrayMode::Hide);
        assert_eq!(cfg.max_y, 64);
        assert_eq!(cfg.update_radius, 2);
        assert!(
            cfg.hidden_blocks
                .contains(&"minecraft:diamond_ore".to_owned())
        );
        assert_eq!(cfg.replacement_blocks.len(), 3);
    }

    #[test]
    fn hide_mode_replaces_buried_ore_but_keeps_exposed_ore() {
        let eng = engine(AntiXrayConfig {
            enabled: true,
            ..Default::default()
        });
        assert!(eng.is_enabled());

        let ore = state("minecraft:diamond_ore");
        let buried = chunk_with_buried(ore);
        let region = region_of(&buried);
        let section = &buried.sections()[1]; // y -48..-33
        let out = eng
            .obfuscate_section(section.blocks(), &region, 0, -48, 0)
            .expect("buried ore must be obfuscated");
        // Section bottom Y (-48) < 0 -> Paper replaces hidden blocks with deepslate
        assert_eq!(out.get(BURIED_INDEX), state("minecraft:deepslate"));

        // Open the block above the ore -> it is exposed and must stay visible
        let mut exposed = buried.clone();
        exposed.set_block(8, -47, 8, 0);
        let region = region_of(&exposed);
        let section = &exposed.sections()[1];
        assert!(
            eng.obfuscate_section(section.blocks(), &region, 0, -48, 0)
                .is_none()
        );
    }

    #[test]
    fn border_ore_stays_hidden_when_neighbour_chunk_is_not_loaded() {
        let eng = engine(AntiXrayConfig {
            enabled: true,
            ..Default::default()
        });
        let ore = state("minecraft:diamond_ore");
        // Ore at local x = 0: its west neighbour lives in the unloaded chunk (-1, 0)
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        chunk.set_block(0, -50, 0, ore);
        let region = BlockRegion::around(&chunk, 1, |_| None);
        let section = &chunk.sections()[0];
        let out = eng
            .obfuscate_section(section.blocks(), &region, 0, -64, 0)
            .expect("border ore must stay hidden");
        assert_eq!(out.get(14 << 8), state("minecraft:deepslate"));
    }

    #[test]
    fn sections_at_or_above_max_y_are_untouched() {
        let eng = engine(AntiXrayConfig {
            enabled: true,
            max_y: 64,
            ..Default::default()
        });
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        let stone = state("minecraft:stone");
        for y in 100..103 {
            for z in 7..10 {
                for x in 7..10 {
                    chunk.set_block(x, y, z, stone);
                }
            }
        }
        chunk.set_block(8, 101, 8, state("minecraft:diamond_ore"));
        let region = region_of(&chunk);
        // Section bottom y = 96 >= max_block_height (64)
        let section = &chunk.sections()[10];
        assert!(
            eng.obfuscate_section(section.blocks(), &region, 0, 96, 0)
                .is_none()
        );
    }

    #[test]
    fn obfuscate_mode_replaces_buried_ore_with_a_fake_ore() {
        let eng = engine(AntiXrayConfig {
            enabled: true,
            mode: AntiXrayMode::Obfuscate,
            ..Default::default()
        });
        let chunk = chunk_with_buried(state("minecraft:diamond_ore"));
        let region = region_of(&chunk);
        let section = &chunk.sections()[1];
        let out = eng
            .obfuscate_section(section.blocks(), &region, 0, -48, 0)
            .expect("buried ore must be obfuscated");
        let replaced = out.get(BURIED_INDEX);
        assert!(
            eng.is_obfuscated(replaced),
            "replacement must be a hidden block"
        );
        assert_ne!(replaced, state("minecraft:stone"));
    }

    #[test]
    fn reveal_triggers_only_on_solid_to_non_solid_below_limit() {
        let eng = engine(AntiXrayConfig {
            enabled: true,
            ..Default::default()
        });
        let stone = state("minecraft:stone");
        let pos = BlockPos::new(0, 10, 0);
        assert!(eng.should_reveal(stone, 0, pos));
        assert!(!eng.should_reveal(0, stone, pos));
        assert!(!eng.should_reveal(stone, state("minecraft:oak_planks"), pos));
        // Above max_block_height (64) + update_radius (2) - 1
        assert!(!eng.should_reveal(stone, 0, BlockPos::new(0, 66, 0)));

        let positions = eng.reveal_positions(pos);
        assert_eq!(positions.len(), 24);
        assert!(positions.contains(&BlockPos::new(-2, 10, 0)));
        assert!(positions.contains(&BlockPos::new(0, 12, 0)));

        let radius_one = engine(AntiXrayConfig {
            enabled: true,
            update_radius: 1,
            ..Default::default()
        });
        assert_eq!(radius_one.reveal_positions(pos).len(), 6);
    }

    #[test]
    fn disabled_engine_does_nothing() {
        let eng = engine(AntiXrayConfig::default());
        assert!(!eng.is_enabled());
        let chunk = chunk_with_buried(state("minecraft:diamond_ore"));
        let region = region_of(&chunk);
        let section = &chunk.sections()[1];
        assert!(
            eng.obfuscate_section(section.blocks(), &region, 0, -48, 0)
                .is_none()
        );
        assert!(!eng.should_reveal(state("minecraft:stone"), 0, BlockPos::new(0, 0, 0)));
    }
}
