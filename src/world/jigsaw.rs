//! Vanilla Jigsaw structure assembly (`net.minecraft.world.level.levelgen.structure.pools.JigsawPlacement`),
//! `Beardifier` terrain adaptation boxes, and cross-chunk `StructureStart` caching.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde_json::Value;

use crate::core::{BlockPos, ChunkPos};

use super::chunk::Chunk;
use super::density::BeardifierBox;
use super::loot_table::LootTableRegistry;
use super::noise::Xoroshiro128PlusPlus;
use super::structure::{StructureRotation, StructureTemplate};

/// Axis-aligned 3D integer bounding box (`net.minecraft.world.level.levelgen.structure.BoundingBox`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundingBox {
    pub min_x: i32,
    pub min_y: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub max_z: i32,
}

impl BoundingBox {
    pub const fn new(
        min_x: i32,
        min_y: i32,
        min_z: i32,
        max_x: i32,
        max_y: i32,
        max_z: i32,
    ) -> Self {
        Self {
            min_x,
            min_y,
            min_z,
            max_x,
            max_y,
            max_z,
        }
    }

    pub const fn from_origin_and_size(
        origin: BlockPos,
        size_x: i32,
        size_y: i32,
        size_z: i32,
    ) -> Self {
        Self {
            min_x: origin.x,
            min_y: origin.y,
            min_z: origin.z,
            max_x: origin.x + size_x - 1,
            max_y: origin.y + size_y - 1,
            max_z: origin.z + size_z - 1,
        }
    }

    #[inline]
    pub const fn intersects(&self, other: &Self) -> bool {
        self.max_x >= other.min_x
            && self.min_x <= other.max_x
            && self.max_y >= other.min_y
            && self.min_y <= other.max_y
            && self.max_z >= other.min_z
            && self.min_z <= other.max_z
    }

    #[inline]
    pub const fn contains(&self, pos: BlockPos) -> bool {
        pos.x >= self.min_x
            && pos.x <= self.max_x
            && pos.y >= self.min_y
            && pos.y <= self.max_y
            && pos.z >= self.min_z
            && pos.z <= self.max_z
    }

    #[inline]
    pub fn union(&self, other: &Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            min_z: self.min_z.min(other.min_z),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
            max_z: self.max_z.max(other.max_z),
        }
    }

    pub const fn to_int_array(&self) -> [i32; 6] {
        [
            self.min_x, self.min_y, self.min_z, self.max_x, self.max_y, self.max_z,
        ]
    }

    pub const fn from_int_array(arr: &[i32]) -> Option<Self> {
        if arr.len() < 6 {
            return None;
        }
        Some(Self {
            min_x: arr[0],
            min_y: arr[1],
            min_z: arr[2],
            max_x: arr[3],
            max_y: arr[4],
            max_z: arr[5],
        })
    }
}

/// Template pool projection mode (`rigid` vs `terrain_matching`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Projection {
    Rigid,
    TerrainMatching,
}

/// Structure terrain adaptation (`beard_thin`, `beard_box`, `bury`, `none`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerrainAdaptation {
    None,
    BeardThin,
    BeardBox,
    Bury,
}

#[derive(Debug, Clone)]
pub struct PoolElement {
    pub location: Option<String>, // None for empty_pool_element
    pub projection: Projection,
    pub weight: u32,
}

#[derive(Debug, Clone)]
pub struct TemplatePool {
    pub id: String,
    pub fallback: String,
    pub elements: Vec<PoolElement>,
}

#[derive(Debug, Clone)]
pub struct JigsawStructureDef {
    pub id: String,
    pub start_pool: String,
    pub size: usize,
    pub max_distance_from_center: i32,
    pub project_start_to_heightmap: bool,
    pub terrain_adaptation: TerrainAdaptation,
}

/// A single placed piece inside an assembled `StructureStart`.
#[derive(Debug, Clone)]
pub struct PlacedPiece {
    pub template_id: String,
    pub origin: BlockPos,
    pub rotation: StructureRotation,
    pub projection: Projection,
    pub bbox: BoundingBox,
    pub ground_level_delta: i32,
}

/// A fully assembled multi-piece structure anchored at `origin_chunk`.
#[derive(Debug, Clone)]
pub struct StructureStart {
    pub structure_id: String,
    pub origin_chunk: ChunkPos,
    pub bbox: BoundingBox,
    pub terrain_adaptation: TerrainAdaptation,
    pub pieces: Vec<PlacedPiece>,
}

impl StructureStart {
    /// Generates `BeardifierBox` entries for all rigid pieces so `DensityArena` can adapt terrain.
    pub fn beardifier_boxes(&self) -> Vec<BeardifierBox> {
        if self.terrain_adaptation == TerrainAdaptation::None {
            return Vec::new();
        }
        let bury = self.terrain_adaptation == TerrainAdaptation::Bury;
        self.pieces
            .iter()
            .filter(|p| p.projection == Projection::Rigid)
            .map(|p| BeardifierBox {
                min_x: p.bbox.min_x,
                min_y: p.bbox.min_y,
                min_z: p.bbox.min_z,
                max_x: p.bbox.max_x,
                max_y: p.bbox.max_y,
                max_z: p.bbox.max_z,
                ground_level_delta: p.ground_level_delta,
                bury,
            })
            .collect()
    }

    /// Stamps the portion of every piece overlapping `chunk` strictly within its 16×16 footprint,
    /// guaranteeing chunk-generation-order independence with zero seams.
    pub fn stamp_into_chunk(
        &self,
        chunk: &mut Chunk,
        pack: &JigsawPack,
        loot: &LootTableRegistry,
        seed: i64,
    ) -> usize {
        let chunk_min_x = chunk.pos().x * 16;
        let chunk_max_x = chunk_min_x + 15;
        let chunk_min_z = chunk.pos().z * 16;
        let chunk_max_z = chunk_min_z + 15;
        if self.bbox.max_x < chunk_min_x
            || self.bbox.min_x > chunk_max_x
            || self.bbox.max_z < chunk_min_z
            || self.bbox.min_z > chunk_max_z
        {
            return 0;
        }

        let mut placed = 0usize;
        for piece in &self.pieces {
            if piece.bbox.max_x < chunk_min_x
                || piece.bbox.min_x > chunk_max_x
                || piece.bbox.max_z < chunk_min_z
                || piece.bbox.min_z > chunk_max_z
            {
                continue;
            }
            if let Some(tpl) = pack.load_template(&piece.template_id) {
                placed += tpl.place_in_chunk(chunk, piece.origin, piece.rotation, seed, Some(loot));
            }
        }
        if placed > 0 {
            chunk.add_structure_reference(&self.structure_id, self.origin_chunk);
            if chunk.pos() == self.origin_chunk {
                chunk.set_structure_start(self.structure_id.clone(), self.bbox);
            }
        }
        placed
    }
}

type StartCacheKey = (i64, String, i32, i32);

/// Loader and lazy template cache for vanilla `template_pool`, `structure`, and `.nbt` files.
#[derive(Debug)]
pub struct JigsawPack {
    data_dir: PathBuf,
    pub pools: HashMap<String, TemplatePool>,
    pub structures: HashMap<String, JigsawStructureDef>,
    templates: RwLock<HashMap<String, Arc<StructureTemplate>>>,
    start_cache: RwLock<HashMap<StartCacheKey, Arc<StructureStart>>>,
}

impl JigsawPack {
    pub fn load_from_datapack(data_dir: impl AsRef<Path>) -> Self {
        let data_dir = data_dir.as_ref().to_path_buf();
        let mut pools = HashMap::new();
        let pool_dir = data_dir.join("minecraft/worldgen/template_pool");
        if pool_dir.is_dir() {
            collect_json(&pool_dir, &pool_dir, &mut |id, val| {
                if let Some(pool) = parse_template_pool(&format!("minecraft:{id}"), &val) {
                    pools.insert(pool.id.clone(), pool);
                }
            });
        }

        let mut structures = HashMap::new();
        let struct_dir = data_dir.join("minecraft/worldgen/structure");
        if struct_dir.is_dir() {
            collect_json(&struct_dir, &struct_dir, &mut |id, val| {
                if val.get("type").and_then(Value::as_str) == Some("minecraft:jigsaw") {
                    let full_id = format!("minecraft:{id}");
                    let start_pool = val
                        .get("start_pool")
                        .and_then(Value::as_str)
                        .unwrap_or("minecraft:empty")
                        .to_owned();
                    let size = val.get("size").and_then(Value::as_u64).unwrap_or(1) as usize;
                    let max_distance_from_center = val
                        .get("max_distance_from_center")
                        .and_then(Value::as_i64)
                        .unwrap_or(80) as i32;
                    let project_start_to_heightmap =
                        val.get("project_start_to_heightmap").is_some();
                    let terrain_adaptation = match val
                        .get("terrain_adaptation")
                        .and_then(Value::as_str)
                        .unwrap_or("none")
                    {
                        "beard_thin" => TerrainAdaptation::BeardThin,
                        "beard_box" => TerrainAdaptation::BeardBox,
                        "bury" => TerrainAdaptation::Bury,
                        _ => TerrainAdaptation::None,
                    };
                    structures.insert(
                        full_id.clone(),
                        JigsawStructureDef {
                            id: full_id,
                            start_pool,
                            size,
                            max_distance_from_center,
                            project_start_to_heightmap,
                            terrain_adaptation,
                        },
                    );
                }
            });
        }

        Self {
            data_dir,
            pools,
            structures,
            templates: RwLock::new(HashMap::new()),
            start_cache: RwLock::new(HashMap::new()),
        }
    }

    /// Loads (and caches) a `.nbt` structure template by resource ID (e.g. `"minecraft:village/plains/..."`).
    pub fn load_template(&self, id: &str) -> Option<Arc<StructureTemplate>> {
        let key = normalize_id(id);
        if let Ok(guard) = self.templates.read()
            && let Some(tpl) = guard.get(&key)
        {
            return Some(Arc::clone(tpl));
        }
        let rel = key.strip_prefix("minecraft:").unwrap_or(&key);
        let path = self
            .data_dir
            .join("minecraft/structure")
            .join(format!("{rel}.nbt"));
        let raw_tpl = StructureTemplate::from_file(&key, &path)
            .ok()
            .or_else(|| super::structure::StructureRegistry::embedded_template(&key))?;
        let tpl = Arc::new(raw_tpl);
        if let Ok(mut guard) = self.templates.write() {
            guard.insert(key, Arc::clone(&tpl));
        }
        Some(tpl)
    }

    /// Assembles (or fetches from the cross-chunk cache) a `StructureStart` for a region cell.
    pub fn get_or_assemble_start(
        &self,
        seed: i64,
        structure_id: &str,
        cell_x: i32,
        cell_z: i32,
        start_pos: BlockPos,
        height_fn: impl Fn(i32, i32) -> i32,
    ) -> Option<Arc<StructureStart>> {
        let key = (seed, normalize_id(structure_id), cell_x, cell_z);
        if let Ok(guard) = self.start_cache.read()
            && let Some(start) = guard.get(&key)
        {
            return Some(Arc::clone(start));
        }
        let start = Arc::new(assemble_jigsaw_structure(
            self,
            structure_id,
            seed ^ ((i64::from(cell_x) << 32) ^ i64::from(cell_z)),
            start_pos,
            height_fn,
        )?);
        if let Ok(mut guard) = self.start_cache.write() {
            guard.insert(key, Arc::clone(&start));
        }
        Some(start)
    }
}

/// Assembles a multi-piece Jigsaw structure via BFS from `structure_id`'s `start_pool`.
pub fn assemble_jigsaw_structure(
    pack: &JigsawPack,
    structure_id: &str,
    seed: i64,
    start_pos: BlockPos,
    height_fn: impl Fn(i32, i32) -> i32,
) -> Option<StructureStart> {
    let def = pack.structures.get(&normalize_id(structure_id))?;
    let start_pool = pack.pools.get(&normalize_id(&def.start_pool))?;
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed ^ 0x4165_7A01_5EED);

    let first_elem = pick_weighted(&start_pool.elements, &mut rng)?;
    let first_loc = first_elem.location.as_deref()?;
    let first_tpl = pack.load_template(first_loc)?;
    let first_rot = StructureRotation::from_hash(rng.next_u64());
    let (fw, fd) = first_rot.rotated_footprint(first_tpl.size[0], first_tpl.size[2]);
    let base_y = if def.project_start_to_heightmap {
        height_fn(start_pos.x, start_pos.z)
    } else {
        start_pos.y
    };
    let origin = BlockPos::new(start_pos.x, base_y, start_pos.z);
    let first_bbox = BoundingBox::from_origin_and_size(origin, fw, first_tpl.size[1], fd);

    let mut pieces = vec![PlacedPiece {
        template_id: first_tpl.id.clone(),
        origin,
        rotation: first_rot,
        projection: first_elem.projection,
        bbox: first_bbox,
        ground_level_delta: 0,
    }];
    let mut total_bbox = first_bbox;

    // BFS queue: (piece_idx, depth)
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    queue.push_back((0, 0));

    let max_pieces = 64usize;
    while let Some((parent_idx, depth)) = queue.pop_front() {
        if depth >= def.size || pieces.len() >= max_pieces {
            continue;
        }
        let parent_piece = pieces[parent_idx].clone();
        let Some(parent_tpl) = pack.load_template(&parent_piece.template_id) else {
            continue;
        };

        for parent_conn in &parent_tpl.jigsaws {
            if pieces.len() >= max_pieces {
                break;
            }
            let pool_id = normalize_id(&parent_conn.pool);
            if pool_id == "minecraft:empty" {
                continue;
            }
            let Some(pool) = pack.pools.get(&pool_id) else {
                continue;
            };

            let (prx, prz) = parent_piece.rotation.transform(
                parent_conn.pos[0],
                parent_conn.pos[2],
                parent_tpl.size[0],
                parent_tpl.size[2],
            );
            let parent_world_pos = BlockPos::new(
                parent_piece.origin.x + prx,
                parent_piece.origin.y + parent_conn.pos[1],
                parent_piece.origin.z + prz,
            );
            let parent_front = parent_conn.front.rotate(parent_piece.rotation);
            let foff = parent_front.offset();
            let target_world_pos = BlockPos::new(
                parent_world_pos.x + foff[0],
                parent_world_pos.y + foff[1],
                parent_world_pos.z + foff[2],
            );

            // Check distance budget from center
            if (target_world_pos.x - origin.x).abs() > def.max_distance_from_center
                || (target_world_pos.z - origin.z).abs() > def.max_distance_from_center
            {
                continue;
            }

            // Try main pool, then fallback pool
            let mut candidate_pools: Vec<&TemplatePool> = vec![pool];
            let fb_id = normalize_id(&pool.fallback);
            if fb_id != "minecraft:empty"
                && let Some(fb) = pack.pools.get(&fb_id)
            {
                candidate_pools.push(fb);
            }

            let mut placed_child = false;
            for cand_pool in candidate_pools {
                if placed_child {
                    break;
                }
                let mut indices: Vec<usize> = (0..cand_pool.elements.len()).collect();
                // Deterministic Fisher-Yates shuffle
                for i in (1..indices.len()).rev() {
                    let j = rng.next_u32_bounded((i + 1) as u32) as usize;
                    indices.swap(i, j);
                }

                for elem_idx in indices {
                    if placed_child {
                        break;
                    }
                    let elem = &cand_pool.elements[elem_idx];
                    let Some(loc) = elem.location.as_deref() else {
                        continue;
                    };
                    let Some(child_tpl) = pack.load_template(loc) else {
                        continue;
                    };
                    let rotations = [
                        StructureRotation::None,
                        StructureRotation::Clockwise90,
                        StructureRotation::Clockwise180,
                        StructureRotation::Counterclockwise90,
                    ];
                    let rot_start = rng.next_u32_bounded(4) as usize;
                    for r_off in 0..4 {
                        let rot = rotations[(rot_start + r_off) % 4];
                        let Some(child_conn) = child_tpl.jigsaws.iter().find(|c| {
                            c.name == parent_conn.target
                                && c.front.rotate(rot) == parent_front.opposite()
                        }) else {
                            continue;
                        };
                        let (crx, crz) = rot.transform(
                            child_conn.pos[0],
                            child_conn.pos[2],
                            child_tpl.size[0],
                            child_tpl.size[2],
                        );
                        let mut child_origin = BlockPos::new(
                            target_world_pos.x - crx,
                            target_world_pos.y - child_conn.pos[1],
                            target_world_pos.z - crz,
                        );
                        if elem.projection == Projection::TerrainMatching {
                            child_origin.y = height_fn(child_origin.x, child_origin.z);
                        }
                        let (cw, cd) = rot.rotated_footprint(child_tpl.size[0], child_tpl.size[2]);
                        let child_bbox = BoundingBox::from_origin_and_size(
                            child_origin,
                            cw,
                            child_tpl.size[1],
                            cd,
                        );
                        // Non-overlap check against all previously placed pieces
                        let overlaps = pieces
                            .iter()
                            .enumerate()
                            .any(|(idx, p)| idx != parent_idx && p.bbox.intersects(&child_bbox));
                        if !overlaps {
                            let new_idx = pieces.len();
                            total_bbox = total_bbox.union(&child_bbox);
                            pieces.push(PlacedPiece {
                                template_id: child_tpl.id.clone(),
                                origin: child_origin,
                                rotation: rot,
                                projection: elem.projection,
                                bbox: child_bbox,
                                ground_level_delta: 0,
                            });
                            queue.push_back((new_idx, depth + 1));
                            placed_child = true;
                            break;
                        }
                    }
                }
            }
        }
    }

    Some(StructureStart {
        structure_id: def.id.clone(),
        origin_chunk: origin.chunk_pos(),
        bbox: total_bbox,
        terrain_adaptation: def.terrain_adaptation,
        pieces,
    })
}

fn pick_weighted<'a>(
    elements: &'a [PoolElement],
    rng: &mut Xoroshiro128PlusPlus,
) -> Option<&'a PoolElement> {
    let total: u32 = elements.iter().map(|e| e.weight).sum();
    if total == 0 {
        return None;
    }
    let mut roll = rng.next_u32_bounded(total);
    for e in elements {
        if roll < e.weight {
            return Some(e);
        }
        roll -= e.weight;
    }
    elements.last()
}

fn parse_template_pool(id: &str, val: &Value) -> Option<TemplatePool> {
    let fallback = val
        .get("fallback")
        .and_then(Value::as_str)
        .unwrap_or("minecraft:empty")
        .to_owned();
    let mut elements = Vec::new();
    if let Some(arr) = val.get("elements").and_then(Value::as_array) {
        for item in arr {
            let weight = item.get("weight").and_then(Value::as_u64).unwrap_or(1) as u32;
            let elem = item.get("element")?;
            let elem_type = elem
                .get("element_type")
                .and_then(Value::as_str)
                .unwrap_or("");
            let projection = match elem.get("projection").and_then(Value::as_str) {
                Some("terrain_matching") => Projection::TerrainMatching,
                _ => Projection::Rigid,
            };
            let location = if elem_type.ends_with("empty_pool_element") {
                None
            } else {
                elem.get("location")
                    .and_then(Value::as_str)
                    .map(normalize_id)
            };
            elements.push(PoolElement {
                location,
                projection,
                weight,
            });
        }
    }
    Some(TemplatePool {
        id: id.to_owned(),
        fallback,
        elements,
    })
}

fn collect_json(root: &Path, dir: &Path, on_file: &mut impl FnMut(String, Value)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_json(root, &path, on_file);
        } else if path.extension().and_then(|s| s.to_str()) == Some("json")
            && let Ok(rel) = path.strip_prefix(root)
            && let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(val) = serde_json::from_str::<Value>(&text)
        {
            let id = rel.with_extension("").to_string_lossy().replace('\\', "/");
            on_file(id, val);
        }
    }
}

fn normalize_id(s: &str) -> String {
    if s.contains(':') {
        s.to_owned()
    } else {
        format!("minecraft:{s}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::chunk::{OVERWORLD_MIN_Y, OVERWORLD_SECTIONS};

    #[test]
    fn assembles_vanilla_village_plains_and_stamps_across_chunks_order_independently() {
        let data_dir = Path::new("assets/vanilla/26.3/data");
        if !data_dir.exists() {
            return;
        }
        let pack = JigsawPack::load_from_datapack(data_dir);
        assert!(pack.pools.len() >= 50);
        assert!(pack.structures.contains_key("minecraft:village_plains"));

        let start = pack
            .get_or_assemble_start(
                42,
                "minecraft:village_plains",
                0,
                0,
                BlockPos::new(8, 64, 8),
                |_, _| 64,
            )
            .expect("assemble village_plains");
        assert!(
            start.pieces.len() >= 3,
            "expected multi-piece village, got {} pieces",
            start.pieces.len()
        );
        // Beardifier boxes generated for rigid pieces
        assert!(!start.beardifier_boxes().is_empty());

        // Stamp into 3x3 chunks in forward and reverse order -> identical chunk blocks
        let loot = LootTableRegistry::empty();
        let mut forward = Vec::new();
        for cz in -1..=1 {
            for cx in -1..=1 {
                let mut chunk =
                    Chunk::new_empty(ChunkPos::new(cx, cz), OVERWORLD_MIN_Y, OVERWORLD_SECTIONS);
                start.stamp_into_chunk(&mut chunk, &pack, &loot, 42);
                forward.push(chunk);
            }
        }
        let mut reverse = Vec::new();
        for cz in (-1..=1).rev() {
            for cx in (-1..=1).rev() {
                let mut chunk =
                    Chunk::new_empty(ChunkPos::new(cx, cz), OVERWORLD_MIN_Y, OVERWORLD_SECTIONS);
                start.stamp_into_chunk(&mut chunk, &pack, &loot, 42);
                reverse.push(chunk);
            }
        }
        reverse.reverse();
        assert_eq!(forward, reverse);

        // Verify Anvil NBT roundtrip preserves structure starts & references
        use crate::world::anvil::{RegistryAnvilMapper, chunk_from_nbt, chunk_to_nbt};
        let origin_chunk = &forward[4]; // ChunkPos(0, 0)
        assert!(
            origin_chunk
                .structure_starts()
                .contains_key("minecraft:village_plains")
        );
        let nbt = chunk_to_nbt(origin_chunk, &RegistryAnvilMapper);
        let restored = chunk_from_nbt(&nbt, &RegistryAnvilMapper, OVERWORLD_SECTIONS).unwrap();
        assert_eq!(restored.structure_starts(), origin_chunk.structure_starts());
        assert_eq!(
            restored.structure_references(),
            origin_chunk.structure_references()
        );
    }
}
