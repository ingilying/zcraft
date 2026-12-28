//! Anvil chunk NBT serialization (`DataVersion = 5023`) and `RegionStorage` directory manager.
//!
//! Mirrors `net.minecraft.world.level.chunk.storage.{SerializableChunkData, RegionFileStorage}`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::core::{BlockStateTable, ChunkPos, GameRegistries, WORLD_VERSION};
use crate::nbt::{NbtCompound, NbtTag};

use super::block_entity::BlockEntity;
use super::chunk::{Chunk, ChunkSection, OVERWORLD_SECTIONS};
use super::error::{Result, WorldError};
use super::jigsaw::BoundingBox;
use super::light::DataLayer;
use super::palette::{PaletteConfig, PalettedContainer};
use super::region::RegionFile;

/// Maps between runtime numeric block state / biome IDs and Anvil NBT string identifiers.
pub trait AnvilIdMapper: Send + Sync {
    fn block_state_to_nbt(&self, state_id: u32) -> NbtCompound;
    fn block_state_from_nbt(&self, entry: &NbtCompound) -> u32;
    fn biome_to_name(&self, biome_id: u32) -> String;
    fn biome_from_name(&self, name: &str) -> u32;
}

/// Registry-backed Anvil NBT mapper covering all 1,286 MC 26.3 blocks and 67 biomes
/// extracted from Paper, with lossless fallback for out-of-range synthetic IDs.
#[derive(Debug, Default, Clone, Copy)]
pub struct RegistryAnvilMapper;

impl AnvilIdMapper for RegistryAnvilMapper {
    fn block_state_to_nbt(&self, state_id: u32) -> NbtCompound {
        let name = GameRegistries::global()
            .block_name_from_state(state_id)
            .unwrap_or_else(|| format!("zcraft:state_{state_id}"));
        let mut entry = NbtCompound::new();
        // MC 26.3 palettes use `id` plus an optional `properties` map for non-default states
        entry.insert("id", NbtTag::String(name));
        let properties = BlockStateTable::global().properties(state_id);
        if !properties.is_empty() {
            entry.insert(
                "properties",
                NbtTag::Compound(properties_to_nbt(&properties)),
            );
        }
        entry
    }

    fn block_state_from_nbt(&self, entry: &NbtCompound) -> u32 {
        // MC 26.3 `BlockState.CODEC` is an either-codec: default states are stored as
        // `{"": "minecraft:stone"}`, non-default states as `{id, properties}`; `Name` is
        // accepted for older saves.
        if let Some(nested) = entry.get_compound("") {
            return self.block_state_from_nbt(nested);
        }
        let Some(name) = entry
            .get_string("id")
            .or_else(|| entry.get_string("Name"))
            .or_else(|| entry.get_string(""))
        else {
            return 0;
        };
        if matches!(
            name,
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
        ) {
            return 0;
        }
        let properties = entry
            .get_compound("properties")
            .map(properties_from_nbt)
            .unwrap_or_default();
        if let Some(id) = BlockStateTable::global().state_id(name, &properties) {
            return id;
        }
        if let Some(id) = GameRegistries::global().block_state_id(name) {
            return id;
        }
        name.strip_prefix("zcraft:state_")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(1)
    }

    fn biome_to_name(&self, biome_id: u32) -> String {
        GameRegistries::global()
            .biome_name(biome_id)
            .unwrap_or_else(|| format!("zcraft:biome_{biome_id}"))
    }

    fn biome_from_name(&self, name: &str) -> u32 {
        if let Some(id) = GameRegistries::global().biome_id(name) {
            return id;
        }
        name.strip_prefix("zcraft:biome_")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0)
    }
}

fn decode_piston(
    tag: &NbtCompound,
    mapper: &dyn AnvilIdMapper,
    chunk: &Chunk,
) -> Option<(crate::core::BlockPos, super::chunk::PistonMove)> {
    let pos = crate::core::BlockPos::new(tag.get_int("x")?, tag.get_int("y")?, tag.get_int("z")?);
    let (x, _, z) = pos.section_local();
    if pos.chunk_pos() != chunk.pos()
        || GameRegistries::global().block_name_static_from_state(chunk.get_block(
            x.into(),
            pos.y,
            z.into(),
        )) != Some("minecraft:moving_piston")
    {
        return None;
    }
    let facing = crate::core::Direction::from_id(tag.get_int("facing")?.try_into().ok()?)?;
    let moved_state = mapper.block_state_from_nbt(tag.get_compound("blockState")?);
    let mut mv =
        super::chunk::PistonMove::new(moved_state, facing, tag.get_byte("extending")? != 0);
    mv.progress = (tag.get_float("progress")?.clamp(0., 1.) * 2.) as u8;
    Some((pos, mv))
}

/// Serializes a `Chunk` into a standard MC 26.3 (`DataVersion = 5023`) Anvil root `NbtCompound`.
pub fn chunk_to_nbt(chunk: &Chunk, mapper: &dyn AnvilIdMapper) -> NbtCompound {
    let min_section_y = chunk.min_y() >> 4;
    let mut root = NbtCompound::new();
    root.insert("DataVersion", NbtTag::Int(WORLD_VERSION));
    root.insert("xPos", NbtTag::Int(chunk.pos().x));
    root.insert("yPos", NbtTag::Int(min_section_y));
    root.insert("zPos", NbtTag::Int(chunk.pos().z));
    root.insert("LastUpdate", NbtTag::Long(0));
    root.insert("InhabitedTime", NbtTag::Long(0));
    root.insert("Status", NbtTag::String("minecraft:full".to_owned()));
    let save_light = !chunk.has_pending_light_updates();
    if save_light && (chunk.block_light().is_some() || chunk.sky_light().is_some()) {
        root.insert("isLightOn", NbtTag::Byte(1));
    }

    let mut sections_list = Vec::with_capacity(chunk.sections().len());
    for (idx, section) in chunk.sections().iter().enumerate() {
        let sec_y = (min_section_y + idx as i32) as i8;
        let mut sec_tag = NbtCompound::new();
        sec_tag.insert("Y", NbtTag::Byte(sec_y));

        // block_states
        let (block_palette, block_data) = section.blocks().to_disk_palette();
        let mut block_states = NbtCompound::new();
        block_states.insert(
            "palette",
            NbtTag::List(
                block_palette
                    .into_iter()
                    .map(|id| NbtTag::Compound(mapper.block_state_to_nbt(id)))
                    .collect(),
            ),
        );
        if let Some(longs) = block_data {
            block_states.insert("data", NbtTag::LongArray(longs));
        }
        sec_tag.insert("block_states", NbtTag::Compound(block_states));

        // biomes
        let (biome_palette, biome_data) = section.biomes().to_disk_palette();
        let mut biomes = NbtCompound::new();
        biomes.insert(
            "palette",
            NbtTag::List(
                biome_palette
                    .into_iter()
                    .map(|id| NbtTag::String(mapper.biome_to_name(id)))
                    .collect(),
            ),
        );
        if let Some(longs) = biome_data {
            biomes.insert("data", NbtTag::LongArray(longs));
        }
        sec_tag.insert("biomes", NbtTag::Compound(biomes));

        if save_light
            && let Some(layer) = chunk.block_light().and_then(|layers| layers.get(idx))
            && !layer.is_all_zero()
        {
            sec_tag.insert("BlockLight", NbtTag::ByteArray(layer.to_i8_vec()));
        }
        if save_light
            && chunk.has_skylight()
            && let Some(layer) = chunk.sky_light().and_then(|layers| layers.get(idx))
            && !layer.is_all_zero()
        {
            sec_tag.insert("SkyLight", NbtTag::ByteArray(layer.to_i8_vec()));
        }

        sections_list.push(NbtTag::Compound(sec_tag));
    }
    root.insert("sections", NbtTag::List(sections_list));

    // Heightmaps
    let hm_longs: Vec<i64> = chunk
        .compute_heightmap()
        .raw()
        .iter()
        .map(|&w| w as i64)
        .collect();
    let mut heightmaps = NbtCompound::new();
    heightmaps.insert("WORLD_SURFACE", NbtTag::LongArray(hm_longs.clone()));
    heightmaps.insert("MOTION_BLOCKING", NbtTag::LongArray(hm_longs));
    root.insert("Heightmaps", NbtTag::Compound(heightmaps));

    let mut be_list: Vec<NbtTag> = chunk
        .block_entities()
        .iter()
        .map(|(&pos, be)| NbtTag::Compound(be.to_nbt(pos)))
        .collect();
    for (pos, mv) in &chunk.piston_destinations {
        let mut tag = NbtCompound::new();
        tag.insert("id", NbtTag::String("minecraft:piston".into()));
        for (key, value) in [
            ("x", pos.x),
            ("y", pos.y),
            ("z", pos.z),
            ("facing", mv.facing as i32),
        ] {
            tag.insert(key, NbtTag::Int(value));
        }
        tag.insert(
            "blockState",
            NbtTag::Compound(mapper.block_state_to_nbt(mv.moved_state)),
        );
        tag.insert("progress", NbtTag::Float(f32::from(mv.progress) * 0.5));
        tag.insert("extending", NbtTag::Byte(i8::from(mv.extending)));
        let head = GameRegistries::global().block_name_static_from_state(mv.moved_state)
            == Some("minecraft:piston_head");
        tag.insert("source", NbtTag::Byte(i8::from(head)));
        be_list.push(NbtTag::Compound(tag));
    }
    root.insert("block_entities", NbtTag::List(be_list));

    let entity_list: Vec<NbtTag> = chunk
        .saved_entities()
        .iter()
        .cloned()
        .map(NbtTag::Compound)
        .collect();
    root.insert("entities", NbtTag::List(entity_list));

    if !chunk.structure_starts().is_empty() || !chunk.structure_references().is_empty() {
        let mut structures = NbtCompound::new();
        let mut starts = NbtCompound::new();
        for (id, bb) in chunk.structure_starts() {
            let mut st = NbtCompound::new();
            st.insert("id", NbtTag::String(id.clone()));
            st.insert("ChunkX", NbtTag::Int(chunk.pos().x));
            st.insert("ChunkZ", NbtTag::Int(chunk.pos().z));
            st.insert("references", NbtTag::Int(0));
            st.insert("Children", NbtTag::List(Vec::new()));
            st.insert("BB", NbtTag::IntArray(bb.to_int_array().to_vec()));
            starts.insert(id.clone(), NbtTag::Compound(st));
        }
        structures.insert("starts", NbtTag::Compound(starts));

        let mut refs = NbtCompound::new();
        for (id, positions) in chunk.structure_references() {
            let packed: Vec<i64> = positions
                .iter()
                .map(|p| (i64::from(p.x) & 0xFFFF_FFFF) | (i64::from(p.z) << 32))
                .collect();
            refs.insert(id.clone(), NbtTag::LongArray(packed));
        }
        structures.insert("References", NbtTag::Compound(refs));
        root.insert("structures", NbtTag::Compound(structures));
    }
    root
}

/// Deserializes an Anvil root `NbtCompound` into a `Chunk`.
pub fn chunk_from_nbt(
    root: &NbtCompound,
    mapper: &dyn AnvilIdMapper,
    section_count: usize,
) -> Result<Chunk> {
    let x = root
        .get_int("xPos")
        .ok_or_else(|| WorldError::InvalidAnvilNbt("missing xPos".to_owned()))?;
    let z = root
        .get_int("zPos")
        .ok_or_else(|| WorldError::InvalidAnvilNbt("missing zPos".to_owned()))?;
    let min_section_y = root.get_int("yPos").unwrap_or(-4);
    let min_y = min_section_y << 4;

    let mut sections: Vec<ChunkSection> = (0..section_count)
        .map(|_| ChunkSection::new_empty())
        .collect();
    let mut block_light_layers = vec![DataLayer::default(); section_count];
    let mut sky_light_layers = vec![DataLayer::default(); section_count];
    let mut has_block_light = false;
    let mut has_sky_light = false;

    if let Some(sec_list) = root.get_list("sections") {
        for tag in sec_list {
            let NbtTag::Compound(sec_tag) = tag else {
                continue;
            };
            let Some(sec_y) = sec_tag.get_byte("Y") else {
                continue;
            };
            let idx_i32 = i32::from(sec_y) - min_section_y;
            if idx_i32 < 0 || (idx_i32 as usize) >= section_count {
                continue;
            }
            let idx = idx_i32 as usize;

            let blocks = match sec_tag.get_compound("block_states") {
                Some(bs) => parse_block_states(bs, mapper)?,
                None => PalettedContainer::new_single(PaletteConfig::BLOCKS, 0),
            };
            let biomes = match sec_tag.get_compound("biomes") {
                Some(bm) => parse_biomes(bm, mapper)?,
                None => PalettedContainer::new_single(PaletteConfig::BIOMES, 0),
            };

            if let Some(NbtTag::ByteArray(bytes)) = sec_tag.get("BlockLight")
                && let Some(layer) = DataLayer::from_i8_slice(bytes)
            {
                block_light_layers[idx] = layer;
                has_block_light = true;
            }
            if let Some(NbtTag::ByteArray(bytes)) = sec_tag.get("SkyLight")
                && let Some(layer) = DataLayer::from_i8_slice(bytes)
            {
                sky_light_layers[idx] = layer;
                has_sky_light = true;
            }

            sections[idx] = ChunkSection::from_parts(blocks, biomes);
        }
    }

    let mut chunk = Chunk::from_parts(ChunkPos::new(x, z), min_y, sections);
    if has_block_light {
        chunk.set_block_light(block_light_layers);
    }
    if has_sky_light {
        chunk.set_sky_light(sky_light_layers);
    }
    if let Some(entity_list) = root.get_list("entities") {
        let entities: Vec<NbtCompound> = entity_list
            .iter()
            .filter_map(|t| match t {
                NbtTag::Compound(c) => Some(c.clone()),
                _ => None,
            })
            .collect();
        chunk.set_saved_entities(entities);
        chunk.mark_clean();
    }
    if let Some(be_list) = root.get_list("block_entities") {
        for tag in be_list {
            if let NbtTag::Compound(c) = tag
                && c.get_string("id") == Some("minecraft:piston")
            {
                if let Some((pos, mv)) = decode_piston(c, mapper, &chunk) {
                    chunk.piston_destinations.insert(pos, mv);
                }
            } else if let NbtTag::Compound(c) = tag
                && let Some((pos, be)) = BlockEntity::from_nbt(c)
            {
                chunk.set_block_entity(pos, be);
            }
        }
    }
    if let Some(structures) = root.get_compound("structures") {
        if let Some(starts) = structures.get_compound("starts") {
            for (id, tag) in starts.iter() {
                let NbtTag::Compound(st) = tag else {
                    continue;
                };
                let direct_bb = st.get("BB").and_then(|t| match t {
                    NbtTag::IntArray(arr) => BoundingBox::from_int_array(arr),
                    _ => None,
                });
                let bb = direct_bb.or_else(|| {
                    let children = st.get_list("Children")?;
                    let mut combined: Option<BoundingBox> = None;
                    for child in children {
                        if let NbtTag::Compound(c) = child
                            && let Some(NbtTag::IntArray(arr)) = c.get("BB")
                            && let Some(cbb) = BoundingBox::from_int_array(arr)
                        {
                            combined = Some(match combined {
                                Some(acc) => BoundingBox::new(
                                    acc.min_x.min(cbb.min_x),
                                    acc.min_y.min(cbb.min_y),
                                    acc.min_z.min(cbb.min_z),
                                    acc.max_x.max(cbb.max_x),
                                    acc.max_y.max(cbb.max_y),
                                    acc.max_z.max(cbb.max_z),
                                ),
                                None => cbb,
                            });
                        }
                    }
                    combined
                });
                if let Some(bb) = bb {
                    chunk.set_structure_start(id.to_owned(), bb);
                }
            }
        }
        if let Some(refs) = structures.get_compound("References") {
            for (id, tag) in refs.iter() {
                if let NbtTag::LongArray(packed) = tag {
                    for &v in packed {
                        let cx = v as i32;
                        let cz = (v >> 32) as i32;
                        chunk.add_structure_reference(id, ChunkPos::new(cx, cz));
                    }
                }
            }
        }
    }
    chunk.mark_clean();
    Ok(chunk)
}

/// Serializes a block state property map into the Anvil `properties` compound.
pub fn properties_to_nbt(properties: &[(String, String)]) -> NbtCompound {
    let mut tag = NbtCompound::new();
    for (key, value) in properties {
        tag.insert(key.clone(), NbtTag::String(value.clone()));
    }
    tag
}

/// Reads a block state property map from an Anvil `properties` compound.
pub fn properties_from_nbt(tag: &NbtCompound) -> Vec<(String, String)> {
    tag.iter()
        .filter_map(|(key, value)| match value {
            NbtTag::String(v) => Some((key.to_owned(), v.clone())),
            _ => None,
        })
        .collect()
}

/// Default block state ID for a palette entry written as a plain string
/// (MC 26.3 `BlockState.CODEC` encodes default states as bare block ids).
fn state_id_from_name(name: &str) -> u32 {
    if matches!(
        name,
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    ) {
        return 0;
    }
    GameRegistries::global().block_state_id(name).unwrap_or(0)
}

fn parse_block_states(bs: &NbtCompound, mapper: &dyn AnvilIdMapper) -> Result<PalettedContainer> {
    let palette_ids: Vec<u32> = match bs.get_list("palette") {
        Some(list) => list
            .iter()
            .map(|t| match t {
                NbtTag::Compound(c) => mapper.block_state_from_nbt(c),
                NbtTag::String(name) => state_id_from_name(name),
                _ => 0,
            })
            .collect(),
        None => Vec::new(),
    };

    let data = match bs.get("data") {
        Some(NbtTag::LongArray(longs)) => Some(longs.as_slice()),
        _ => None,
    };

    Ok(PalettedContainer::from_disk_palette(
        PaletteConfig::BLOCKS,
        palette_ids,
        data,
    )?)
}

fn parse_biomes(bm: &NbtCompound, mapper: &dyn AnvilIdMapper) -> Result<PalettedContainer> {
    let palette_ids: Vec<u32> = match bm.get_list("palette") {
        Some(list) => list
            .iter()
            .filter_map(|t| match t {
                NbtTag::String(name) => Some(mapper.biome_from_name(name)),
                _ => None,
            })
            .collect(),
        None => Vec::new(),
    };

    let data = match bm.get("data") {
        Some(NbtTag::LongArray(longs)) => Some(longs.as_slice()),
        _ => None,
    };

    Ok(PalettedContainer::from_disk_palette(
        PaletteConfig::BIOMES,
        palette_ids,
        data,
    )?)
}

/// Manages a directory of Anvil `.mca` region files (`region/r.<rx>.<rz>.mca`).
pub struct RegionStorage {
    dir: PathBuf,
    regions: HashMap<(i32, i32), RegionFile>,
    section_count: usize,
    has_skylight: bool,
    mapper: Box<dyn AnvilIdMapper>,
}

impl RegionStorage {
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            regions: HashMap::new(),
            section_count: OVERWORLD_SECTIONS,
            has_skylight: true,
            mapper: Box::new(RegistryAnvilMapper),
        })
    }

    /// Configures the dimension section count and skylight flag used when reloading chunks.
    pub fn with_dimension_layout(mut self, section_count: usize, has_skylight: bool) -> Self {
        self.section_count = section_count;
        self.has_skylight = has_skylight;
        self
    }

    pub fn with_mapper(mut self, mapper: Box<dyn AnvilIdMapper>) -> Self {
        self.mapper = mapper;
        self
    }

    /// Loads a chunk from its `.mca` region file, returning `Ok(None)` if not yet saved.
    pub fn load_chunk(&mut self, pos: ChunkPos) -> Result<Option<Chunk>> {
        let region_coords = pos.region_coords();
        let (local_x, local_z) = pos.region_local();
        let path = self.region_path(region_coords.0, region_coords.1);

        if !self.regions.contains_key(&region_coords) && !path.exists() {
            return Ok(None);
        }

        let region = self.get_or_open_region(region_coords.0, region_coords.1)?;
        let Some(root) = region.read_chunk_nbt(local_x, local_z)? else {
            return Ok(None);
        };
        let mut chunk = chunk_from_nbt(&root, self.mapper.as_ref(), self.section_count)?;
        chunk.set_has_skylight(self.has_skylight);
        Ok(Some(chunk))
    }

    /// Serializes and saves a chunk to its `.mca` region file.
    pub fn save_chunk(&mut self, chunk: &Chunk) -> Result<()> {
        let pos = chunk.pos();
        let (rx, rz) = pos.region_coords();
        let (local_x, local_z) = pos.region_local();
        let root = chunk_to_nbt(chunk, self.mapper.as_ref());
        let region = self.get_or_open_region(rx, rz)?;
        region.write_chunk_nbt(local_x, local_z, &root)
    }

    fn region_path(&self, rx: i32, rz: i32) -> PathBuf {
        self.dir.join(format!("r.{rx}.{rz}.mca"))
    }

    fn get_or_open_region(&mut self, rx: i32, rz: i32) -> Result<&mut RegionFile> {
        let key = (rx, rz);
        if !self.regions.contains_key(&key) {
            let path = self.region_path(rx, rz);
            let rf = RegionFile::open(&path)?;
            self.regions.insert(key, rf);
        }
        Ok(self.regions.get_mut(&key).unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::region::RegionCompression;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let unique = format!(
            "zcraft_test_{}_{}_{}",
            tag,
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        );
        let dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn non_default_block_states_roundtrip_with_properties() {
        use crate::core::BlockStateTable;
        use crate::world::generator::{ChunkGenerator, SuperflatGenerator};

        let table = BlockStateTable::global();
        let default = GameRegistries::global()
            .block_state_id("minecraft:oak_log")
            .unwrap();
        let axis_x = table
            .state_id("minecraft:oak_log", &[("axis".to_owned(), "x".to_owned())])
            .expect("axis=x state exists");
        assert_ne!(axis_x, default);

        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        chunk.set_block(3, 10, 5, axis_x);
        let nbt = chunk_to_nbt(&chunk, &RegistryAnvilMapper);
        let back = chunk_from_nbt(&nbt, &RegistryAnvilMapper, OVERWORLD_SECTIONS).unwrap();
        assert_eq!(back.get_block(3, 10, 5), axis_x);
        // Default states stay property-free
        assert_eq!(back.get_block(0, -64, 0), 1);
    }

    #[test]
    fn region_file_write_read_overwrite_delete_and_reopen() {
        let dir = temp_test_dir("region");
        let path = dir.join("r.0.0.mca");

        let mut c1 = NbtCompound::new();
        c1.insert("DataVersion", NbtTag::Int(WORLD_VERSION));
        c1.insert("xPos", NbtTag::Int(0));
        c1.insert("zPos", NbtTag::Int(0));

        let mut c2 = NbtCompound::new();
        c2.insert("DataVersion", NbtTag::Int(WORLD_VERSION));
        c2.insert("xPos", NbtTag::Int(5));
        c2.insert("zPos", NbtTag::Int(7));
        // Larger payload to span multiple sectors when uncompressed
        c2.insert("blob", NbtTag::ByteArray(vec![0x2A; 6000]));

        {
            let mut rf = RegionFile::open(&path).unwrap();
            assert!(!rf.has_chunk(0, 0));
            rf.write_chunk_nbt_with_compression(0, 0, &c1, RegionCompression::Zlib)
                .unwrap();
            rf.write_chunk_nbt_with_compression(5, 7, &c2, RegionCompression::None)
                .unwrap();
            rf.write_chunk_nbt_with_compression(1, 2, &c1, RegionCompression::Gzip)
                .unwrap();
            rf.write_chunk_nbt_with_compression(2, 3, &c2, RegionCompression::Lz4)
                .unwrap();

            assert_eq!(rf.read_chunk_nbt(0, 0).unwrap(), Some(c1.clone()));
            assert_eq!(rf.read_chunk_nbt(5, 7).unwrap(), Some(c2.clone()));
            assert_eq!(rf.read_chunk_nbt(1, 2).unwrap(), Some(c1.clone()));
            assert_eq!(rf.read_chunk_nbt(2, 3).unwrap(), Some(c2.clone()));

            // Delete (1, 2) and overwrite (0, 0)
            rf.delete_chunk(1, 2).unwrap();
            assert!(!rf.has_chunk(1, 2));
            assert_eq!(rf.read_chunk_nbt(1, 2).unwrap(), None);

            c1.insert("updated", NbtTag::Byte(1));
            rf.write_chunk_nbt(0, 0, &c1).unwrap();
        }

        // Reopen from disk and verify persistence
        {
            let mut rf = RegionFile::open(&path).unwrap();
            assert_eq!(rf.read_chunk_nbt(0, 0).unwrap(), Some(c1));
            assert_eq!(rf.read_chunk_nbt(5, 7).unwrap(), Some(c2.clone()));
            assert_eq!(rf.read_chunk_nbt(2, 3).unwrap(), Some(c2));
            assert_eq!(rf.read_chunk_nbt(1, 2).unwrap(), None);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn anvil_chunk_roundtrip_including_direct_palette_and_multi_region() {
        use crate::world::generator::{ChunkGenerator, SuperflatGenerator};

        let dir = temp_test_dir("anvil");

        let regs = GameRegistries::global();
        let grass_state = regs.block_state_id("minecraft:grass_block").unwrap();
        let dirt_state = regs.block_state_id("minecraft:dirt").unwrap();
        let bedrock_state = regs.block_state_id("minecraft:bedrock").unwrap();
        let distinct_states: Vec<u32> = (1..=270u32)
            .map(|idx| {
                let name = regs.block_name(idx).unwrap();
                regs.block_state_id(&name).unwrap()
            })
            .collect();

        let mut chunk_a = SuperflatGenerator::default().generate_chunk(ChunkPos::new(0, 0));
        chunk_a.set_block(1, -48, 2, grass_state);
        chunk_a.set_block(3, 12, 4, dirt_state);
        chunk_a.set_block(5, 100, 6, bedrock_state);
        // Force a section into Direct palette (>256 distinct block states)
        for (i, &state_id) in distinct_states.iter().enumerate() {
            let x = i % 16;
            let z = (i / 16) % 16;
            let y = 16 + ((i / 256) as i32);
            chunk_a.set_block(x, y, z, state_id);
        }

        let mut chunk_b = SuperflatGenerator {
            floor_block_state_id: dirt_state,
        }
        .generate_chunk(ChunkPos::new(-33, 35)); // different region (-2, 1)
        chunk_b.set_block(15, 0, 15, 1);

        {
            let mut storage = RegionStorage::open(&dir).unwrap();
            storage.save_chunk(&chunk_a).unwrap();
            storage.save_chunk(&chunk_b).unwrap();
        }

        assert!(dir.join("r.0.0.mca").exists());
        assert!(dir.join("r.-2.1.mca").exists());

        {
            let mut storage = RegionStorage::open(&dir).unwrap();
            assert_eq!(storage.load_chunk(ChunkPos::new(99, 99)).unwrap(), None);

            let loaded_a = storage.load_chunk(ChunkPos::new(0, 0)).unwrap().unwrap();
            assert_eq!(loaded_a.get_block(0, -64, 0), 1);
            assert_eq!(loaded_a.get_block(1, -48, 2), grass_state);
            assert_eq!(loaded_a.get_block(3, 12, 4), dirt_state);
            assert_eq!(loaded_a.get_block(5, 100, 6), bedrock_state);
            for (i, &state_id) in distinct_states.iter().enumerate() {
                let x = i % 16;
                let z = (i / 16) % 16;
                let y = 16 + ((i / 256) as i32);
                assert_eq!(loaded_a.get_block(x, y, z), state_id);
            }

            let loaded_b = storage.load_chunk(ChunkPos::new(-33, 35)).unwrap().unwrap();
            assert_eq!(loaded_b.get_block(0, -64, 0), dirt_state);
            assert_eq!(loaded_b.get_block(15, 0, 15), 1);
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
