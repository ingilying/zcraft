//! Data-driven Minecraft structure templates (`.nbt`) and deterministic grid-spread
//! structure placement (`net.minecraft.world.level.levelgen.structure`).
//!
//! All buildings are loaded purely from `.nbt` structure template files and placement rules
//! (no hardcoded building geometry in Rust).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::{BlockPos, BlockStateTable, ChunkPos, GameRegistries, Identifier};
use crate::nbt::{NbtAccounter, NbtCompound, NbtTag, read_auto_named_root, write_gzip_named_root};

use super::anvil::{properties_from_nbt, properties_to_nbt};
use super::block_entity::BlockEntity;
use super::chunk::Chunk;
use super::error::{Result, WorldError};
use super::loot_table::LootTableRegistry;
use super::noise::coord_hash;

/// 90-degree Y-axis rotation applied when stamping a `StructureTemplate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StructureRotation {
    #[default]
    None,
    Clockwise90,
    Clockwise180,
    Counterclockwise90,
}

impl StructureRotation {
    pub fn from_hash(h: u64) -> Self {
        match h & 3 {
            0 => Self::None,
            1 => Self::Clockwise90,
            2 => Self::Clockwise180,
            _ => Self::Counterclockwise90,
        }
    }

    #[inline]
    pub fn transform(self, x: i32, z: i32, size_x: i32, size_z: i32) -> (i32, i32) {
        match self {
            Self::None => (x, z),
            Self::Clockwise90 => (size_z - 1 - z, x),
            Self::Clockwise180 => (size_x - 1 - x, size_z - 1 - z),
            Self::Counterclockwise90 => (z, size_x - 1 - x),
        }
    }

    /// Apply FRONT_BACK reflection before the template's clockwise rotation.
    pub(super) fn transform_state(self, state: u32, mirror: bool, water: bool) -> u32 {
        if !mirror && !water && self == Self::None {
            return state;
        }
        let table = BlockStateTable::global();
        if !table.has_any_properties(state) {
            return state;
        }
        let mut props = [("", ""); 16];
        let mut len = 0usize;
        for pair in table.raw_properties(state) {
            if len >= props.len() {
                return self.transform_state_owned(state, mirror, water);
            }
            props[len] = pair;
            len += 1;
        }
        let turns = self as usize;
        let directions = ["north", "east", "south", "west"];
        let rotate = |dir: &str| -> Option<&'static str> {
            directions.iter().position(|&d| d == dir).map(|i| {
                let i = if mirror { (4 - i) % 4 } else { i };
                directions[(i + turns) % 4]
            })
        };
        let swap_shape = |val: &'static str| -> Option<&'static str> {
            match val {
                "inner_left" => Some("inner_right"),
                "inner_right" => Some("inner_left"),
                "outer_left" => Some("outer_right"),
                "outer_right" => Some("outer_left"),
                "ascending_left" => Some("ascending_right"),
                "ascending_right" => Some("ascending_left"),
                "bottom_left" => Some("bottom_right"),
                "bottom_right" => Some("bottom_left"),
                "top_left" => Some("top_right"),
                "top_right" => Some("top_left"),
                _ => None,
            }
        };

        let mut changed = false;
        for (key, value) in &mut props[..len] {
            match *key {
                "facing" => {
                    if let Some(d) = rotate(value)
                        && d != *value
                    {
                        *value = d;
                        changed = true;
                    }
                }
                "axis" if turns % 2 == 1 && *value != "y" => {
                    *value = if *value == "x" { "z" } else { "x" };
                    changed = true;
                }
                "waterlogged" if water && *value != "true" => {
                    *value = "true";
                    changed = true;
                }
                "hinge" if mirror => {
                    *value = if *value == "left" { "right" } else { "left" };
                    changed = true;
                }
                "shape" if mirror => {
                    if let Some(swapped) = swap_shape(value) {
                        *value = swapped;
                        changed = true;
                    } else if value.ends_with("_left") || value.ends_with("_right") {
                        return self.transform_state_owned(state, mirror, water);
                    }
                }
                _ => {
                    if let Some(d) = rotate(key)
                        && d != *key
                    {
                        *key = d;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            return state;
        }
        GameRegistries::global()
            .block_name_static_from_state(state)
            .and_then(|name| table.state_id_from_str_pairs(name, &props[..len]))
            .unwrap_or(state)
    }

    #[cold]
    fn transform_state_owned(self, state: u32, mirror: bool, water: bool) -> u32 {
        let table = BlockStateTable::global();
        let mut props = table.properties(state);
        if props.is_empty() {
            return state;
        }
        let turns = self as usize;
        let directions = ["north", "east", "south", "west"];
        let rotate = |dir: &str| {
            directions.iter().position(|&d| d == dir).map(|i| {
                let i = if mirror { (4 - i) % 4 } else { i };
                directions[(i + turns) % 4]
            })
        };
        for (key, value) in &mut props {
            match key.as_str() {
                "facing" => {
                    if let Some(d) = rotate(value) {
                        *value = d.to_owned();
                    }
                }
                "axis" if turns % 2 == 1 && value != "y" => {
                    *value = if value == "x" { "z" } else { "x" }.to_owned();
                }
                "waterlogged" if water => *value = "true".to_owned(),
                "hinge" if mirror => {
                    *value = if value == "left" { "right" } else { "left" }.to_owned()
                }
                "shape" if mirror && value.ends_with("_left") => {
                    *value = value.replace("_left", "_right")
                }
                "shape" if mirror && value.ends_with("_right") => {
                    *value = value.replace("_right", "_left")
                }
                _ => {
                    if let Some(d) = rotate(key) {
                        *key = d.to_owned();
                    }
                }
            }
        }
        GameRegistries::global()
            .block_name_static_from_state(state)
            .and_then(|name| table.state_id(name, &props))
            .unwrap_or(state)
    }

    #[inline]
    pub fn rotated_footprint(self, size_x: i32, size_z: i32) -> (i32, i32) {
        match self {
            Self::None | Self::Clockwise180 => (size_x, size_z),
            Self::Clockwise90 | Self::Counterclockwise90 => (size_z, size_x),
        }
    }
}

/// A single block offset inside a `StructureTemplate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StructureBlock {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub state_id: u32,
}

/// A chest block inside a `.nbt` structure template with its optional vanilla `LootTable` ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructureChest {
    pub pos: [i32; 3],
    pub loot_table: Option<String>,
}

/// Generated structure template row. Blocks are packed as `(x, y, z, state_id)` tuples.
pub struct StructureTemplateStatic {
    pub id: &'static str,
    pub size: [i32; 3],
    pub blocks: &'static [(i16, i16, i16, u16)],
    pub chests: &'static [StructureChestStatic],
    pub jigsaws: &'static [JigsawConnectorStatic],
}

pub struct JigsawConnectorStatic {
    pub pos: [i32; 3],
    pub front: Direction6,
    pub name: &'static str,
    pub target: &'static str,
    pub pool: &'static str,
    pub final_state: u32,
    pub joint: &'static str,
}

pub struct StructureChestStatic {
    pub pos: [i32; 3],
    pub loot_table: Option<&'static str>,
}

pub struct StructureRuleStatic {
    pub id: &'static str,
    pub templates: &'static [&'static str],
    pub biomes: &'static [&'static str],
    pub spacing: i32,
    pub separation: i32,
    pub salt: i64,
    pub y_offset: i32,
}

include!("../generated/structures.rs");

/// 6-way cardinal direction for Jigsaw connectors (`minecraft:jigsaw` `orientation` front face).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction6 {
    North,
    South,
    East,
    West,
    Up,
    Down,
}

impl Direction6 {
    pub fn from_jigsaw_orientation(orientation: &str) -> Self {
        let front = orientation.split('_').next().unwrap_or("north");
        match front {
            "south" => Self::South,
            "east" => Self::East,
            "west" => Self::West,
            "up" => Self::Up,
            "down" => Self::Down,
            _ => Self::North,
        }
    }

    pub const fn opposite(self) -> Self {
        match self {
            Self::North => Self::South,
            Self::South => Self::North,
            Self::East => Self::West,
            Self::West => Self::East,
            Self::Up => Self::Down,
            Self::Down => Self::Up,
        }
    }

    pub const fn offset(self) -> [i32; 3] {
        match self {
            Self::North => [0, 0, -1],
            Self::South => [0, 0, 1],
            Self::East => [1, 0, 0],
            Self::West => [-1, 0, 0],
            Self::Up => [0, 1, 0],
            Self::Down => [0, -1, 0],
        }
    }

    pub const fn rotate(self, rot: StructureRotation) -> Self {
        match (self, rot) {
            (d, StructureRotation::None) => d,
            (Self::Up, _) => Self::Up,
            (Self::Down, _) => Self::Down,
            (Self::North, StructureRotation::Clockwise90) => Self::East,
            (Self::East, StructureRotation::Clockwise90) => Self::South,
            (Self::South, StructureRotation::Clockwise90) => Self::West,
            (Self::West, StructureRotation::Clockwise90) => Self::North,
            (Self::North, StructureRotation::Clockwise180) => Self::South,
            (Self::South, StructureRotation::Clockwise180) => Self::North,
            (Self::East, StructureRotation::Clockwise180) => Self::West,
            (Self::West, StructureRotation::Clockwise180) => Self::East,
            (Self::North, StructureRotation::Counterclockwise90) => Self::West,
            (Self::West, StructureRotation::Counterclockwise90) => Self::South,
            (Self::South, StructureRotation::Counterclockwise90) => Self::East,
            (Self::East, StructureRotation::Counterclockwise90) => Self::North,
        }
    }
}

/// Extracted `minecraft:jigsaw` connector from a vanilla `.nbt` structure template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JigsawConnector {
    pub pos: [i32; 3],
    pub front: Direction6,
    pub name: String,
    pub target: String,
    pub pool: String,
    pub final_state: u32,
    pub joint: String,
}

/// Reusable 3D structure blueprint parsed from a vanilla `.nbt` structure file.
#[derive(Debug, Clone, PartialEq)]
pub struct StructureTemplate {
    pub id: String,
    pub size: [i32; 3],
    pub blocks: Vec<StructureBlock>,
    pub chests: Vec<StructureChest>,
    pub jigsaws: Vec<JigsawConnector>,
}

impl StructureTemplate {
    /// Loads a `.nbt` structure file from disk.
    pub fn from_file(id: impl Into<String>, path: impl AsRef<Path>) -> Result<Self> {
        let bytes = fs::read(path.as_ref())?;
        Self::from_nbt_bytes(id, &bytes)
    }

    /// Parses a vanilla Minecraft structure `.nbt` file (Gzip/Zlib/uncompressed).
    ///
    /// Automatically skips vanilla structure-authoring markers (`minecraft:structure_void`,
    /// `minecraft:jigsaw`, `minecraft:structure_block`).
    pub fn from_nbt_bytes(id: impl Into<String>, bytes: &[u8]) -> Result<Self> {
        let (_, root_tag) = read_auto_named_root(bytes, &mut NbtAccounter::unlimited())?;
        let NbtTag::Compound(root) = root_tag else {
            return Err(WorldError::InvalidAnvilNbt(
                "structure template root must be a compound".to_owned(),
            ));
        };

        let size_list = root
            .get_list("size")
            .ok_or_else(|| WorldError::InvalidAnvilNbt("missing structure size".to_owned()))?;
        if size_list.len() != 3 {
            return Err(WorldError::InvalidAnvilNbt(
                "structure size must have 3 ints".to_owned(),
            ));
        }
        let mut size = [0i32; 3];
        for (i, item) in size_list.iter().enumerate() {
            if let NbtTag::Int(v) = item {
                size[i] = *v;
            }
        }

        let regs = GameRegistries::global();

        enum PaletteEntry {
            Block(u32),
            Jigsaw(Direction6),
            Skip,
        }
        let mut palette_ids: Vec<PaletteEntry> = Vec::new();
        if let Some(palette) = root.get_list("palette") {
            for entry in palette {
                let mapped = if let NbtTag::String(name) = entry {
                    if name == "minecraft:jigsaw" {
                        PaletteEntry::Jigsaw(Direction6::North)
                    } else if matches!(
                        name.as_str(),
                        "minecraft:structure_void" | "minecraft:structure_block"
                    ) {
                        PaletteEntry::Skip
                    } else {
                        PaletteEntry::Block(regs.block_state_id(name).unwrap_or(0))
                    }
                } else if let NbtTag::Compound(c) = entry {
                    let c = c.get_compound("").unwrap_or(c);
                    match c
                        .get_string("id")
                        .or_else(|| c.get_string("Name"))
                        .or_else(|| c.get_string(""))
                    {
                        Some("minecraft:jigsaw") => {
                            let orient = c
                                .get_compound("properties")
                                .and_then(|p| p.get_string("orientation"))
                                .unwrap_or("north_up");
                            PaletteEntry::Jigsaw(Direction6::from_jigsaw_orientation(orient))
                        }
                        Some("minecraft:structure_void" | "minecraft:structure_block") => {
                            PaletteEntry::Skip
                        }
                        Some(name) => {
                            let properties = c
                                .get_compound("properties")
                                .map(properties_from_nbt)
                                .unwrap_or_default();
                            let state = BlockStateTable::global()
                                .state_id(name, &properties)
                                .or_else(|| regs.block_state_id(name))
                                .unwrap_or(0);
                            PaletteEntry::Block(state)
                        }
                        None => PaletteEntry::Block(0),
                    }
                } else {
                    PaletteEntry::Block(0)
                };
                palette_ids.push(mapped);
            }
        }

        let mut blocks = Vec::new();
        let mut chests = Vec::new();
        let mut jigsaws = Vec::new();
        if let Some(raw_blocks) = root.get_list("blocks") {
            for entry in raw_blocks {
                let NbtTag::Compound(c) = entry else {
                    continue;
                };
                let Some(pos) = c.get_list("pos") else {
                    continue;
                };
                if pos.len() != 3 {
                    continue;
                }
                let (NbtTag::Int(x), NbtTag::Int(y), NbtTag::Int(z)) = (&pos[0], &pos[1], &pos[2])
                else {
                    continue;
                };
                let state_idx = c.get_int("state").unwrap_or(0) as usize;
                match palette_ids.get(state_idx) {
                    Some(PaletteEntry::Block(state_id)) => {
                        blocks.push(StructureBlock {
                            x: *x,
                            y: *y,
                            z: *z,
                            state_id: *state_id,
                        });
                        if regs.block_name_from_state(*state_id).as_deref()
                            == Some("minecraft:chest")
                        {
                            let loot_table = c
                                .get_compound("nbt")
                                .and_then(|nbt| nbt.get_string("LootTable"))
                                .map(ToOwned::to_owned);
                            chests.push(StructureChest {
                                pos: [*x, *y, *z],
                                loot_table,
                            });
                        }
                    }
                    Some(PaletteEntry::Jigsaw(front)) => {
                        let nbt = c.get_compound("nbt");
                        let name = nbt
                            .and_then(|n| n.get_string("name"))
                            .unwrap_or("minecraft:empty")
                            .to_owned();
                        let target = nbt
                            .and_then(|n| n.get_string("target"))
                            .unwrap_or("minecraft:empty")
                            .to_owned();
                        let pool = nbt
                            .and_then(|n| n.get_string("pool"))
                            .unwrap_or("minecraft:empty")
                            .to_owned();
                        let joint = nbt
                            .and_then(|n| n.get_string("joint"))
                            .unwrap_or("rollable")
                            .to_owned();
                        let final_state_str = nbt
                            .and_then(|n| n.get_string("final_state"))
                            .unwrap_or("minecraft:air");
                        let final_state = parse_final_state_string(final_state_str);
                        jigsaws.push(JigsawConnector {
                            pos: [*x, *y, *z],
                            front: *front,
                            name,
                            target,
                            pool,
                            final_state,
                            joint,
                        });
                        if final_state != 0 {
                            blocks.push(StructureBlock {
                                x: *x,
                                y: *y,
                                z: *z,
                                state_id: final_state,
                            });
                        }
                    }
                    _ => continue,
                }
            }
        }

        Ok(Self {
            id: id.into(),
            size,
            blocks,
            chests,
            jigsaws,
        })
    }

    /// Serializes this template to a vanilla Gzip-compressed `.nbt` structure file.
    pub fn to_nbt_bytes(&self) -> Result<Vec<u8>> {
        let regs = GameRegistries::global();
        let mut palette_map: HashMap<u32, i32> = HashMap::new();
        let mut palette_tags: Vec<NbtTag> = Vec::new();
        let mut block_tags: Vec<NbtTag> = Vec::with_capacity(self.blocks.len());

        for blk in &self.blocks {
            let idx = *palette_map.entry(blk.state_id).or_insert_with(|| {
                let next = palette_tags.len() as i32;
                let mut entry = NbtCompound::new();
                let name = regs
                    .block_name_from_state(blk.state_id)
                    .unwrap_or_else(|| "minecraft:air".to_owned());
                // MC 26.3 structure palettes use `id` plus an optional `properties` map
                entry.insert("id", NbtTag::String(name));
                let properties = BlockStateTable::global().properties(blk.state_id);
                if !properties.is_empty() {
                    entry.insert(
                        "properties",
                        NbtTag::Compound(properties_to_nbt(&properties)),
                    );
                }
                palette_tags.push(NbtTag::Compound(entry));
                next
            });
            let mut b = NbtCompound::new();
            b.insert(
                "pos",
                NbtTag::List(vec![
                    NbtTag::Int(blk.x),
                    NbtTag::Int(blk.y),
                    NbtTag::Int(blk.z),
                ]),
            );
            b.insert("state", NbtTag::Int(idx));
            block_tags.push(NbtTag::Compound(b));
        }

        let mut root = NbtCompound::new();
        root.insert(
            "size",
            NbtTag::List(vec![
                NbtTag::Int(self.size[0]),
                NbtTag::Int(self.size[1]),
                NbtTag::Int(self.size[2]),
            ]),
        );
        root.insert("palette", NbtTag::List(palette_tags));
        root.insert("blocks", NbtTag::List(block_tags));
        root.insert("entities", NbtTag::List(vec![]));
        Ok(write_gzip_named_root("", &NbtTag::Compound(root))?)
    }

    /// Places the slice of this structure overlapping `chunk` at world `origin` with `rotation`.
    pub fn place_in_chunk(
        &self,
        chunk: &mut Chunk,
        origin: BlockPos,
        rotation: StructureRotation,
        loot_seed: i64,
        loot_tables: Option<&LootTableRegistry>,
    ) -> usize {
        let min_wx = chunk.pos().x * 16;
        let max_wx = min_wx + 15;
        let min_wz = chunk.pos().z * 16;
        let max_wz = min_wz + 15;
        let (foot_x, foot_z) = rotation.rotated_footprint(self.size[0], self.size[2]);

        if origin.x + foot_x <= min_wx
            || origin.x > max_wx
            || origin.z + foot_z <= min_wz
            || origin.z > max_wz
        {
            return 0;
        }

        let mut placed = 0;
        for blk in &self.blocks {
            let (rx, rz) = rotation.transform(blk.x, blk.z, self.size[0], self.size[2]);
            let wx = origin.x + rx;
            let wy = origin.y + blk.y;
            let wz = origin.z + rz;
            if wx < min_wx || wx > max_wx || wz < min_wz || wz > max_wz {
                continue;
            }
            if chunk
                .set_block(
                    (wx - min_wx) as usize,
                    wy,
                    (wz - min_wz) as usize,
                    rotation.transform_state(blk.state_id, false, false),
                )
                .is_some()
            {
                placed += 1;
            }
        }

        for chest in &self.chests {
            let [cx, cy, cz] = chest.pos;
            let (rx, rz) = rotation.transform(cx, cz, self.size[0], self.size[2]);
            let wx = origin.x + rx;
            let wy = origin.y + cy;
            let wz = origin.z + rz;
            if wx >= min_wx && wx <= max_wx && wz >= min_wz && wz <= max_wz {
                let mut be = BlockEntity::new_chest();
                if let (Some(reg), Some(table_id)) = (
                    loot_tables,
                    chest.loot_table.as_deref().or_else(|| {
                        (self.id == "minecraft:igloo/bottom")
                            .then_some("minecraft:chests/igloo_chest")
                    }),
                ) && let Some(table) = reg.get(table_id)
                    && let BlockEntity::Chest { items } = &mut be
                {
                    let seed = coord_hash(loot_seed, wx, wy, wz);
                    for (slot, stack) in table.roll(seed).into_iter().take(27).enumerate() {
                        items.insert(slot as u8, stack);
                    }
                }
                chunk.set_block_entity(BlockPos::new(wx, wy, wz), be);
            }
        }

        placed
    }
}

/// Data-driven structure placement rule parsed from vanilla `worldgen/structure_set/*.json`,
/// `worldgen/structure/*.json`, `worldgen/template_pool/**/*.json`, and biome tag JSONs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructureRule {
    pub id: String,
    /// Candidate `.nbt` template identifiers (chosen deterministically per placement cell).
    pub templates: Vec<String>,
    /// Resolved biome identifiers where this structure may spawn (e.g. `["minecraft:plains"]`).
    pub biomes: Vec<String>,
    pub spacing: i32,
    pub separation: i32,
    pub salt: i64,
    #[serde(default)]
    pub y_offset: i32,
}

impl StructureRule {
    /// Deterministic chunk origin inside a `(grid_x, grid_z)` placement cell.
    pub fn chunk_in_cell(&self, world_seed: i64, grid_x: i32, grid_z: i32) -> ChunkPos {
        let mut rng = super::noise::WorldgenRandom::new_legacy(0);
        rng.set_large_feature_with_salt(world_seed, grid_x, grid_z, self.salt as i32);
        let range = (self.spacing - self.separation).max(1) as u32;
        let ox = rng.next_u32_bounded(range) as i32;
        let oz = rng.next_u32_bounded(range) as i32;
        ChunkPos::new(grid_x * self.spacing + ox, grid_z * self.spacing + oz)
    }

    pub fn matches_biome(&self, biome_name: &str) -> bool {
        self.biomes.iter().any(|b| b == biome_name)
    }

    /// Deterministically picks one `.nbt` template identifier from `self.templates`.
    pub fn pick_template(&self, hash: u64) -> Option<&str> {
        if self.templates.is_empty() {
            None
        } else {
            Some(&self.templates[(hash as usize) % self.templates.len()])
        }
    }
}

/// Loaded `.nbt` structure templates, placement rules, and chest loot tables for a world.
#[derive(Debug, Clone, Default)]
pub struct StructureRegistry {
    templates: HashMap<String, StructureTemplate>,
    rules: Vec<StructureRule>,
    loot_tables: LootTableRegistry,
}

impl StructureRegistry {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn new(templates: HashMap<String, StructureTemplate>, rules: Vec<StructureRule>) -> Self {
        Self {
            templates,
            rules,
            loot_tables: LootTableRegistry::empty(),
        }
    }

    pub fn with_loot_tables(mut self, loot_tables: LootTableRegistry) -> Self {
        self.loot_tables = loot_tables;
        self
    }

    pub fn loot_tables(&self) -> &LootTableRegistry {
        &self.loot_tables
    }

    /// Looks up a single compile-time embedded structure template by resource ID.
    pub fn embedded_template(id: &str) -> Option<StructureTemplate> {
        let t = STRUCTURE_TEMPLATES.iter().find(|t| t.id == id)?;
        Some(StructureTemplate {
            id: t.id.to_owned(),
            size: t.size,
            blocks: t
                .blocks
                .iter()
                .map(|&(x, y, z, state_id)| StructureBlock {
                    x: i32::from(x),
                    y: i32::from(y),
                    z: i32::from(z),
                    state_id: u32::from(state_id),
                })
                .collect(),
            chests: t
                .chests
                .iter()
                .map(|c| StructureChest {
                    pos: c.pos,
                    loot_table: c.loot_table.map(ToOwned::to_owned),
                })
                .collect(),
            jigsaws: t
                .jigsaws
                .iter()
                .map(|j| JigsawConnector {
                    pos: j.pos,
                    front: j.front,
                    name: j.name.to_owned(),
                    target: j.target.to_owned(),
                    pool: j.pool.to_owned(),
                    final_state: j.final_state,
                    joint: j.joint.to_owned(),
                })
                .collect(),
        })
    }

    /// Builds the registry from compile-time generated vanilla structure tables.
    pub fn embedded() -> Self {
        let templates: HashMap<String, StructureTemplate> = STRUCTURE_TEMPLATES
            .iter()
            .map(|t| {
                (
                    t.id.to_owned(),
                    StructureTemplate {
                        id: t.id.to_owned(),
                        size: t.size,
                        blocks: t
                            .blocks
                            .iter()
                            .map(|&(x, y, z, state_id)| StructureBlock {
                                x: i32::from(x),
                                y: i32::from(y),
                                z: i32::from(z),
                                state_id: u32::from(state_id),
                            })
                            .collect(),
                        chests: t
                            .chests
                            .iter()
                            .map(|c| StructureChest {
                                pos: c.pos,
                                loot_table: c.loot_table.map(ToOwned::to_owned),
                            })
                            .collect(),
                        jigsaws: t
                            .jigsaws
                            .iter()
                            .map(|j| JigsawConnector {
                                pos: j.pos,
                                front: j.front,
                                name: j.name.to_owned(),
                                target: j.target.to_owned(),
                                pool: j.pool.to_owned(),
                                final_state: j.final_state,
                                joint: j.joint.to_owned(),
                            })
                            .collect(),
                    },
                )
            })
            .collect();
        let rules = STRUCTURE_RULES
            .iter()
            .map(|r| StructureRule {
                id: r.id.to_owned(),
                templates: r.templates.iter().map(|t| (*t).to_owned()).collect(),
                biomes: r.biomes.iter().map(|b| (*b).to_owned()).collect(),
                spacing: r.spacing,
                separation: r.separation,
                salt: r.salt,
                y_offset: r.y_offset,
            })
            .collect();
        Self {
            templates,
            rules,
            loot_tables: LootTableRegistry::embedded().chests_only(),
        }
    }

    /// Iterates `(id, template)` for every loaded template.
    pub fn templates(&self) -> &HashMap<String, StructureTemplate> {
        &self.templates
    }

    /// Resolves `<data_dir>/<namespace>/structure/<path>.nbt` for a template identifier.
    pub fn resolve_template_path(data_dir: &Path, template_id: &str) -> Option<PathBuf> {
        let ident = Identifier::parse(template_id).ok()?;
        Some(
            data_dir
                .join(ident.namespace())
                .join("structure")
                .join(format!("{}.nbt", ident.path())),
        )
    }

    /// Loads all data-driven surface structures directly from an extracted vanilla `data/` directory
    /// (`worldgen/structure_set/*.json` -> `worldgen/structure/*.json` -> `worldgen/template_pool/**/*.json`
    /// + `tags/worldgen/biome/**/*.json` -> `structure/**/*.nbt`).
    pub fn load_from_vanilla_datapack(data_dir: impl AsRef<Path>) -> Self {
        let data_dir = data_dir.as_ref();
        let set_dir = data_dir.join("minecraft/worldgen/structure_set");
        let Ok(entries) = fs::read_dir(&set_dir) else {
            return Self::empty();
        };

        struct RawRule {
            id: String,
            valid_ids: Vec<String>,
            biomes: Vec<String>,
            spacing: i32,
            separation: i32,
            salt: i64,
        }

        let mut biome_tag_cache: HashMap<String, Vec<String>> = HashMap::new();
        let mut pending_templates: HashMap<String, PathBuf> = HashMap::new();
        let mut raw_rules: Vec<RawRule> = Vec::new();

        let mut set_paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        set_paths.sort();

        for set_path in set_paths {
            let Ok(text) = fs::read_to_string(&set_path) else {
                continue;
            };
            let Ok(set_json) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            let Some(placement) = set_json.get("placement") else {
                continue;
            };
            if placement.get("type").and_then(|v| v.as_str()) != Some("minecraft:random_spread") {
                continue;
            }
            let spacing = placement
                .get("spacing")
                .and_then(|v| v.as_i64())
                .unwrap_or(32) as i32;
            let separation = placement
                .get("separation")
                .and_then(|v| v.as_i64())
                .unwrap_or(8) as i32;
            let salt = placement.get("salt").and_then(|v| v.as_i64()).unwrap_or(0);

            let Some(struct_list) = set_json.get("structures").and_then(|v| v.as_array()) else {
                continue;
            };

            for item in struct_list {
                let Some(struct_id) = item.get("structure").and_then(|v| v.as_str()) else {
                    continue;
                };
                let Ok(struct_ident) = Identifier::parse(struct_id) else {
                    continue;
                };
                let struct_path = data_dir
                    .join(struct_ident.namespace())
                    .join("worldgen/structure")
                    .join(format!("{}.json", struct_ident.path()));
                let Ok(struct_text) = fs::read_to_string(&struct_path) else {
                    continue;
                };
                let Ok(struct_json) = serde_json::from_str::<serde_json::Value>(&struct_text)
                else {
                    continue;
                };

                if struct_json.get("step").and_then(|v| v.as_str()) != Some("surface_structures") {
                    continue;
                }

                let biomes =
                    resolve_biomes_field(data_dir, struct_json.get("biomes"), &mut biome_tag_cache);
                if biomes.is_empty() {
                    continue;
                }

                let candidate_templates = resolve_structure_templates(data_dir, &struct_json);
                let mut valid_ids = Vec::new();
                for tpl_id in candidate_templates {
                    if pending_templates.contains_key(&tpl_id) {
                        valid_ids.push(tpl_id);
                        continue;
                    }
                    let Some(nbt_path) = Self::resolve_template_path(data_dir, &tpl_id) else {
                        continue;
                    };
                    if !nbt_path.is_file() {
                        continue;
                    }
                    pending_templates.insert(tpl_id.clone(), nbt_path);
                    valid_ids.push(tpl_id);
                }

                if !valid_ids.is_empty() {
                    raw_rules.push(RawRule {
                        id: struct_id.to_owned(),
                        valid_ids,
                        biomes,
                        spacing,
                        separation,
                        salt,
                    });
                }
            }
        }

        let pending_vec: Vec<(String, PathBuf)> = pending_templates.into_iter().collect();
        let (templates, loot_tables) = rayon::join(
            || {
                use rayon::prelude::*;
                pending_vec
                    .into_par_iter()
                    .filter_map(|(tpl_id, nbt_path)| {
                        StructureTemplate::from_file(&tpl_id, &nbt_path)
                            .ok()
                            .map(|tpl| (tpl_id, tpl))
                    })
                    .collect::<HashMap<_, _>>()
            },
            || LootTableRegistry::load_chests_from_datapack(data_dir),
        );

        let rules = raw_rules
            .into_iter()
            .filter_map(|raw| {
                let loaded_ids: Vec<String> = raw
                    .valid_ids
                    .into_iter()
                    .filter(|tid| templates.contains_key(tid))
                    .collect();
                (!loaded_ids.is_empty()).then_some(StructureRule {
                    id: raw.id,
                    templates: loaded_ids,
                    biomes: raw.biomes,
                    spacing: raw.spacing,
                    separation: raw.separation,
                    salt: raw.salt,
                    y_offset: 0,
                })
            })
            .collect();

        Self {
            templates,
            rules,
            loot_tables,
        }
    }

    pub fn rules(&self) -> &[StructureRule] {
        &self.rules
    }

    pub fn template(&self, id: &str) -> Option<&StructureTemplate> {
        self.templates.get(id)
    }

    pub fn template_count(&self) -> usize {
        self.templates.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

pub(super) fn resolve_biomes_field(
    data_dir: &Path,
    field: Option<&serde_json::Value>,
    cache: &mut HashMap<String, Vec<String>>,
) -> Vec<String> {
    let mut out = Vec::new();
    match field {
        Some(serde_json::Value::String(s)) => {
            if let Some(tag) = s.strip_prefix('#') {
                out.extend(resolve_biome_tag(data_dir, tag, cache, 0));
            } else {
                out.push(s.clone());
            }
        }
        Some(serde_json::Value::Array(arr)) => {
            for v in arr {
                if let Some(s) = v.as_str() {
                    if let Some(tag) = s.strip_prefix('#') {
                        out.extend(resolve_biome_tag(data_dir, tag, cache, 0));
                    } else {
                        out.push(s.to_owned());
                    }
                }
            }
        }
        _ => {}
    }
    out.sort();
    out.dedup();
    out
}

fn resolve_biome_tag(
    data_dir: &Path,
    tag_id: &str,
    cache: &mut HashMap<String, Vec<String>>,
    depth: u8,
) -> Vec<String> {
    if depth > 8 {
        return Vec::new();
    }
    if let Some(cached) = cache.get(tag_id) {
        return cached.clone();
    }
    let Ok(ident) = Identifier::parse(tag_id) else {
        return Vec::new();
    };
    let path = data_dir
        .join(ident.namespace())
        .join("tags/worldgen/biome")
        .join(format!("{}.json", ident.path()));
    let Ok(text) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let mut resolved = Vec::new();
    if let Some(values) = json.get("values").and_then(|v| v.as_array()) {
        for v in values {
            let entry = v
                .as_str()
                .or_else(|| v.get("id").and_then(|id| id.as_str()));
            if let Some(s) = entry {
                if let Some(sub) = s.strip_prefix('#') {
                    resolved.extend(resolve_biome_tag(data_dir, sub, cache, depth + 1));
                } else {
                    resolved.push(s.to_owned());
                }
            }
        }
    }
    resolved.sort();
    resolved.dedup();
    cache.insert(tag_id.to_owned(), resolved.clone());
    resolved
}

fn resolve_structure_templates(data_dir: &Path, struct_json: &serde_json::Value) -> Vec<String> {
    let mut result = Vec::new();

    if let Some(pool_id) = struct_json.get("start_pool").and_then(|v| v.as_str())
        && let Ok(pool_ident) = Identifier::parse(pool_id)
    {
        let pool_path = data_dir
            .join(pool_ident.namespace())
            .join("worldgen/template_pool")
            .join(format!("{}.json", pool_ident.path()));
        if let Ok(pool_text) = fs::read_to_string(&pool_path)
            && let Ok(pool_json) = serde_json::from_str::<serde_json::Value>(&pool_text)
            && let Some(elements) = pool_json.get("elements").and_then(|v| v.as_array())
        {
            for el in elements {
                if let Some(loc) = el
                    .get("element")
                    .and_then(|e| e.get("location"))
                    .and_then(|l| l.as_str())
                    && !result.iter().any(|existing| existing == loc)
                {
                    result.push(loc.to_owned());
                }
            }
        }
    }

    if result.is_empty()
        && let Some(struct_type) = struct_json.get("type").and_then(|v| v.as_str())
        && let Ok(ident) = Identifier::parse(struct_type)
    {
        let dir = data_dir
            .join(ident.namespace())
            .join("structure")
            .join(ident.path());
        if dir.is_dir()
            && let Ok(entries) = fs::read_dir(&dir)
        {
            let mut nbt_names: Vec<String> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("nbt"))
                .filter_map(|p| {
                    p.file_stem()
                        .and_then(|s| s.to_str())
                        .map(ToOwned::to_owned)
                })
                .collect();
            nbt_names.sort();
            if struct_type == "minecraft:igloo" {
                result.extend(
                    ["top", "middle", "bottom"].map(|part| format!("minecraft:igloo/{part}")),
                );
            } else if let Some(first) = nbt_names.into_iter().next() {
                result.push(format!("{}:{}/{}", ident.namespace(), ident.path(), first));
            }
        }
    }

    result
}

/// Parses a Jigsaw `final_state` string such as `"minecraft:grass_block"` or
/// `"minecraft:oak_stairs[facing=north,half=bottom]"` into a block state ID.
fn parse_final_state_string(raw: &str) -> u32 {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || matches!(
            trimmed,
            "minecraft:air"
                | "minecraft:cave_air"
                | "minecraft:void_air"
                | "minecraft:structure_void"
        )
    {
        return 0;
    }
    let regs = GameRegistries::global();
    if let Some((name, rest)) = trimmed.split_once('[') {
        let props_str = rest.trim_end_matches(']');
        let props: Vec<(String, String)> = props_str
            .split(',')
            .filter_map(|pair| {
                let (k, v) = pair.split_once('=')?;
                Some((k.trim().to_owned(), v.trim().to_owned()))
            })
            .collect();
        BlockStateTable::global()
            .state_id(name, &props)
            .or_else(|| regs.block_state_id(name))
            .unwrap_or(0)
    } else {
        regs.block_state_id(trimmed).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::chunk::{OVERWORLD_MIN_Y, OVERWORLD_SECTIONS};

    #[test]
    fn nbt_structure_template_roundtrips_and_places_across_chunk_boundaries() {
        let regs = GameRegistries::global();
        let planks = regs.block_state_id("minecraft:oak_planks").unwrap();
        let chest = regs.block_state_id("minecraft:chest").unwrap();

        let original = StructureTemplate {
            id: "test:cabin".to_owned(),
            size: [6, 3, 4],
            blocks: vec![
                StructureBlock {
                    x: 0,
                    y: 0,
                    z: 0,
                    state_id: planks,
                },
                StructureBlock {
                    x: 5,
                    y: 0,
                    z: 3,
                    state_id: planks,
                },
                StructureBlock {
                    x: 4,
                    y: 1,
                    z: 2,
                    state_id: chest,
                },
            ],
            chests: vec![StructureChest {
                pos: [4, 1, 2],
                loot_table: None,
            }],
            jigsaws: Vec::new(),
        };

        let bytes = original.to_nbt_bytes().unwrap();
        let loaded = StructureTemplate::from_nbt_bytes("test:cabin", &bytes).unwrap();
        assert_eq!(loaded.size, [6, 3, 4]);
        assert_eq!(loaded.blocks.len(), 3);
        assert_eq!(loaded.chests.len(), 1);

        // Place straddling chunk (0, 0) and chunk (1, 0) at x = 14
        let origin = BlockPos::new(14, 64, 4);
        let mut chunk_a =
            Chunk::new_empty(ChunkPos::new(0, 0), OVERWORLD_MIN_Y, OVERWORLD_SECTIONS);
        let mut chunk_b =
            Chunk::new_empty(ChunkPos::new(1, 0), OVERWORLD_MIN_Y, OVERWORLD_SECTIONS);

        assert_eq!(
            loaded.place_in_chunk(&mut chunk_a, origin, StructureRotation::None, 42, None),
            1
        );
        assert_eq!(
            loaded.place_in_chunk(&mut chunk_b, origin, StructureRotation::None, 42, None),
            2
        );
        assert!(
            chunk_b
                .block_entities()
                .contains_key(&BlockPos::new(18, 65, 6))
        );
    }

    #[test]
    fn vanilla_template_palette_decodes_to_real_blocks() {
        // MC 26.3 templates store palette entries as `{id, properties}` (or bare block ids),
        // so a wrong key silently turns every block into air.
        let path = Path::new("assets/vanilla/26.3/data/minecraft/structure/desert_well/well.nbt");
        let bytes = std::fs::read(path).unwrap();
        let template = StructureTemplate::from_nbt_bytes("minecraft:desert_well/well", &bytes)
            .expect("vanilla template must parse");
        let non_air = template.blocks.iter().filter(|b| b.state_id != 0).count();
        assert!(
            non_air > 0,
            "vanilla template palette decoded to air only ({} blocks)",
            template.blocks.len()
        );
    }

    #[test]
    fn loads_all_vanilla_structure_sets_and_templates_from_datapack_if_present() {
        let data_dir = Path::new("assets/vanilla/26.3/data");
        let registry = StructureRegistry::load_from_vanilla_datapack(data_dir);
        let embedded = StructureRegistry::embedded();
        assert_eq!(
            embedded.rules(),
            registry.rules(),
            "generated structure rules must match datapack"
        );
        assert_eq!(
            embedded.templates(),
            registry.templates(),
            "generated structure templates must match datapack"
        );
        assert_eq!(
            embedded.loot_tables().len(),
            registry.loot_tables().len(),
            "generated chest loot tables must match datapack"
        );
        assert!(
            registry.rules().len() >= 5,
            "expected >=5 vanilla surface structure rules, got {}",
            registry.rules().len()
        );
        assert!(
            registry.template_count() >= 5,
            "expected >=5 vanilla NBT templates loaded, got {}",
            registry.template_count()
        );
        assert!(
            registry
                .rules()
                .iter()
                .any(|r| r.id == "minecraft:village_plains" && r.matches_biome("minecraft:plains"))
        );
        assert!(
            registry
                .rules()
                .iter()
                .any(|r| r.id == "minecraft:pillager_outpost")
        );
    }
}
