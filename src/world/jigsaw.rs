//! Vanilla Jigsaw structure assembly (`net.minecraft.world.level.levelgen.structure.pools.JigsawPlacement`),
//! `Beardifier` terrain adaptation boxes, and cross-chunk `StructureStart` caching.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use rayon::prelude::*;
use serde_json::Value;

use crate::core::{BlockPos, ChunkPos};

use super::chunk::Chunk;
use super::density::BeardifierBox;
use super::loot_table::LootTableRegistry;
use super::noise::WorldgenRandom;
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
    pub processors: Option<String>,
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
    pub use_expansion_hack: bool,
    pub terrain_adaptation: TerrainAdaptation,
}

/// A single placed piece inside an assembled `StructureStart`.
#[derive(Debug, Clone)]
pub struct PlacedPiece {
    pub template_id: String,
    pub origin: BlockPos,
    pub rotation: StructureRotation,
    pub projection: Projection,
    pub processors: Option<String>,
    pub bbox: BoundingBox,
    pub ground_level_delta: i32,
    pub junctions: Vec<BlockPos>,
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
                beard_box: self.terrain_adaptation == TerrainAdaptation::BeardBox,
                junction: false,
            })
            .chain(
                self.pieces
                    .iter()
                    .flat_map(|p| &p.junctions)
                    .map(|p| BeardifierBox {
                        min_x: p.x,
                        min_y: p.y,
                        min_z: p.z,
                        max_x: p.x,
                        max_y: p.y,
                        max_z: p.z,
                        ground_level_delta: 0,
                        bury: false,
                        beard_box: false,
                        junction: true,
                    }),
            )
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
        self.stamp_with_surface(chunk, pack, loot, seed, None)
    }

    pub(super) fn stamp_with_surface(
        &self,
        chunk: &mut Chunk,
        pack: &JigsawPack,
        loot: &LootTableRegistry,
        seed: i64,
        surface: Option<&[i32; 256]>,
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
                if piece.projection == Projection::TerrainMatching {
                    placed += stamp_terrain_piece(chunk, piece, &tpl, surface);
                } else if piece.processors.as_deref() == Some("minecraft:farm_savanna") {
                    use super::overworld_decor::{block_name, st};
                    let mut farm = (*tpl).clone();
                    for b in &mut farm.blocks {
                        if block_name(b.state_id) != "minecraft:wheat" {
                            continue;
                        }
                        let (dx, dz) = piece.rotation.transform(b.x, b.z, tpl.size[0], tpl.size[2]);
                        let pos = piece.origin;
                        let mut rng = WorldgenRandom::new_legacy(super::noise::mth_get_seed(
                            pos.x + dx,
                            pos.y + b.y,
                            pos.z + dz,
                        ));
                        if rng.next_f32() < 0.1 {
                            b.state_id = st("minecraft:melon_stem");
                        }
                    }
                    placed +=
                        farm.place_in_chunk(chunk, piece.origin, piece.rotation, seed, Some(loot));
                } else {
                    placed +=
                        tpl.place_in_chunk(chunk, piece.origin, piece.rotation, seed, Some(loot));
                }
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

fn stamp_terrain_piece(
    chunk: &mut Chunk,
    piece: &PlacedPiece,
    tpl: &StructureTemplate,
    snapshot: Option<&[i32; 256]>,
) -> usize {
    use super::overworld_decor::{is_air, is_water, st};
    // GravityProcessor uses WORLD_SURFACE_WG - 1 plus local Y. Resolve the whole
    // template before writing so one block cannot raise another in its column.
    let mut pending = Vec::new();
    let mut heights = [None; 256];
    for b in &tpl.blocks {
        let (dx, dz) = piece.rotation.transform(b.x, b.z, tpl.size[0], tpl.size[2]);
        let (x, z) = (piece.origin.x + dx, piece.origin.z + dz);
        if x >> 4 != chunk.pos().x || z >> 4 != chunk.pos().z {
            continue;
        }
        let (lx, lz) = ((x & 15) as usize, (z & 15) as usize);
        let surface = *heights[lx + 16 * lz].get_or_insert_with(|| {
            if let Some(map) = snapshot {
                return map[lx + 16 * lz] - 1;
            }
            (chunk.min_y()..chunk.max_y())
                .rev()
                .find(|&y| !is_air(chunk.get_block(lx, y, lz)))
                .unwrap_or(chunk.min_y() - 1)
        });
        let y = surface + b.y;
        let mut state = b.state_id;
        if piece.processors.as_deref() == Some("minecraft:street_savanna") {
            // RuleProcessor runs before the terrain projection's GravityProcessor.
            let template_y = piece.origin.y + b.y;
            let water = is_water(chunk.get_block(lx, template_y, lz));
            if state == st("minecraft:dirt_path") {
                let mut random =
                    WorldgenRandom::new_legacy(super::noise::mth_get_seed(x, template_y, z));
                if water {
                    state = st("minecraft:acacia_planks");
                } else if random.next_f32() < 0.2 {
                    state = st("minecraft:grass_block");
                }
            } else if water
                && (state == st("minecraft:dirt") || state == st("minecraft:grass_block"))
            {
                state = st("minecraft:water");
            }
        }
        pending.push((lx, y, lz, state));
    }
    for &(x, y, z, state) in &pending {
        chunk.set_block(x, y, z, state);
    }
    pending.len()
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
        let pool_dir = data_dir.join("minecraft/worldgen/template_pool");
        let struct_dir = data_dir.join("minecraft/worldgen/structure");
        let (pools, structures) = rayon::join(
            || {
                if !pool_dir.is_dir() {
                    return HashMap::new();
                }
                load_json_tree_parallel(&pool_dir)
                    .into_iter()
                    .filter_map(|(id, val)| {
                        let pool = parse_template_pool(&format!("minecraft:{id}"), &val)?;
                        Some((pool.id.clone(), pool))
                    })
                    .collect()
            },
            || {
                if !struct_dir.is_dir() {
                    return HashMap::new();
                }
                load_json_tree_parallel(&struct_dir)
                    .into_iter()
                    .filter_map(|(id, val)| {
                        if val.get("type").and_then(Value::as_str) != Some("minecraft:jigsaw") {
                            return None;
                        }
                        let full_id = format!("minecraft:{id}");
                        let start_pool = val
                            .get("start_pool")
                            .and_then(Value::as_str)
                            .unwrap_or("minecraft:empty")
                            .to_owned();
                        let size = val.get("size").and_then(Value::as_u64).unwrap_or(1) as usize;
                        let max_distance_from_center =
                            val.get("max_distance_from_center")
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
                        Some((
                            full_id.clone(),
                            JigsawStructureDef {
                                id: full_id,
                                start_pool,
                                size,
                                max_distance_from_center,
                                project_start_to_heightmap,
                                use_expansion_hack: val["use_expansion_hack"] == true,
                                terrain_adaptation,
                            },
                        ))
                    })
                    .collect()
            },
        );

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
        // FeaturePoolElement is a one-block box with a nameless downward connector.
        if key.starts_with("feature:") {
            return Some(Arc::new(StructureTemplate {
                id: key,
                size: [1; 3],
                blocks: vec![],
                chests: vec![],
                jigsaws: vec![super::structure::JigsawConnector {
                    pos: [0; 3],
                    front: super::structure::Direction6::Down,
                    name: String::new(),
                    target: "minecraft:empty".into(),
                    pool: "minecraft:empty".into(),
                    final_state: 0,
                    joint: "rollable".into(),
                }],
            }));
        }
        let rel = key.strip_prefix("minecraft:").unwrap_or(&key);
        let path = self
            .data_dir
            .join("minecraft/structure")
            .join(format!("{rel}.nbt"));
        let mut raw_tpl = StructureTemplate::from_file(&key, &path)
            .ok()
            .or_else(|| super::structure::StructureRegistry::embedded_template(&key))?;
        raw_tpl
            .jigsaws
            .sort_by_key(|j| (j.pos[1], j.pos[0], j.pos[2]));
        // Legacy village elements use STRUCTURE_AND_AIR.
        if key.starts_with("minecraft:village/") {
            raw_tpl.blocks.retain(|b| b.state_id != 0);
        }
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
        height_fn: impl FnMut(i32, i32) -> i32,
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
            seed,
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
    mut height_fn: impl FnMut(i32, i32) -> i32,
) -> Option<StructureStart> {
    let def = pack.structures.get(&normalize_id(structure_id))?;
    let start_pool = pack.pools.get(&normalize_id(&def.start_pool))?;
    let mut rng = WorldgenRandom::new_legacy(0);
    let anchor = start_pos.chunk_pos();
    rng.set_large_feature_seed(seed, anchor.x, anchor.z);
    let first_rot = StructureRotation::from_hash(rng.next_u32_bounded(4) as u64);

    let first_elem = pick_weighted(&start_pool.elements, &mut rng)?;
    let first_loc = first_elem.location.as_deref()?;
    let first_tpl = pack.load_template(first_loc)?;
    let (fw, fd) = first_rot.rotated_footprint(first_tpl.size[0], first_tpl.size[2]);
    // The Java template rotates around local (0,0). Our transform uses the low corner.
    let (ox, oz) = first_rot.transform(0, 0, first_tpl.size[0], first_tpl.size[2]);
    let (x, z) = (start_pos.x - ox, start_pos.z - oz);
    let center = ((2 * x + fw - 1) / 2, (2 * z + fd - 1) / 2);
    let base_y = if def.project_start_to_heightmap {
        height_fn(center.0, center.1)
    } else {
        start_pos.y
    };
    let origin = BlockPos::new(x, base_y, z);
    let first_bbox = BoundingBox::from_origin_and_size(origin, fw, first_tpl.size[1], fd);

    let mut pieces = vec![PlacedPiece {
        template_id: first_tpl.id.clone(),
        origin,
        rotation: first_rot,
        projection: first_elem.projection,
        processors: first_elem.processors.clone(),
        bbox: first_bbox,
        ground_level_delta: 1,
        junctions: Vec::new(),
    }];
    let mut total_bbox = first_bbox;

    // BFS queue: (piece_idx, depth)
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    queue.push_back((0, 0));

    // Inward connectors share the free space inside their parent. Descendants
    // using outward connectors stay in that same space.
    let mut spaces = vec![None::<usize>];
    let mut expanded_heights = HashMap::new();
    while let Some((parent_idx, depth)) = queue.pop_front() {
        if depth > def.size {
            continue;
        }
        let parent_piece = pieces[parent_idx].clone();
        let Some(parent_tpl) = pack.load_template(&parent_piece.template_id) else {
            continue;
        };

        let mut connectors: Vec<_> = parent_tpl.jigsaws.iter().collect();
        shuffle(&mut connectors, &mut rng);
        for parent_conn in connectors {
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

            // Even candidates outside the assembly bounds consume shuffle draws.
            // Check the rotated box after selecting the candidate and connector.
            // Try main pool, then fallback pool
            let mut source_height = None;
            let mut candidates = Vec::new();
            if depth < def.size {
                candidates.extend(shuffled_pool(pool, &mut rng));
            }
            if let Some(fallback) = pack.pools.get(&normalize_id(&pool.fallback)) {
                candidates.extend(shuffled_pool(fallback, &mut rng));
            }
            'candidate: for elem in candidates {
                let Some(loc) = elem.location.as_deref() else {
                    break;
                };
                let Some(child_tpl) = pack.load_template(loc) else {
                    continue;
                };
                let mut rotations = [
                    StructureRotation::None,
                    StructureRotation::Clockwise90,
                    StructureRotation::Clockwise180,
                    StructureRotation::Counterclockwise90,
                ];
                shuffle(&mut rotations, &mut rng);
                for rot in rotations {
                    let mut targets: Vec<_> = child_tpl.jigsaws.iter().collect();
                    shuffle(&mut targets, &mut rng);
                    for child_conn in targets {
                        if (!child_conn.name.is_empty() && child_conn.name != parent_conn.target)
                            || child_conn.front.rotate(rot) != parent_front.opposite()
                        {
                            continue;
                        }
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
                        if elem.projection == Projection::TerrainMatching
                            || parent_piece.projection == Projection::TerrainMatching
                        {
                            child_origin.y = *source_height.get_or_insert_with(|| {
                                height_fn(parent_world_pos.x, parent_world_pos.z) + 1
                            }) - child_conn.pos[1];
                        }
                        let (cw, cd) = rot.rotated_footprint(child_tpl.size[0], child_tpl.size[2]);
                        let h = if def.use_expansion_hack && child_tpl.size[1] <= 16 {
                            *expanded_heights
                                .entry(loc)
                                .or_insert_with(|| expanded_height(pack, &child_tpl))
                        } else {
                            child_tpl.size[1]
                        };
                        let child_bbox = BoundingBox::from_origin_and_size(child_origin, cw, h, cd);
                        // Children of an inward-facing connector must fit inside the parent.
                        let inside = parent_piece.bbox.contains(target_world_pos);
                        let space = if inside {
                            Some(parent_idx)
                        } else {
                            spaces[parent_idx]
                        };
                        let bounds = if let Some(owner) = space {
                            pieces[owner].bbox
                        } else {
                            let r = def.max_distance_from_center;
                            BoundingBox::new(
                                center.0 - r,
                                base_y + 1 - r,
                                center.1 - r,
                                center.0 + r,
                                base_y + 1 + r,
                                center.1 + r,
                            )
                        };
                        if !bounds.contains(child_origin)
                            || !bounds.contains(BlockPos::new(
                                child_bbox.max_x,
                                child_bbox.max_y,
                                child_bbox.max_z,
                            ))
                        {
                            continue;
                        }
                        // Only siblings sharing a free space can obstruct each other.
                        let overlaps = pieces
                            .iter()
                            .enumerate()
                            .any(|(idx, p)| spaces[idx] == space && p.bbox.intersects(&child_bbox));
                        if !overlaps {
                            let new_idx = pieces.len();
                            total_bbox = total_bbox.union(&child_bbox);
                            let delta_y = parent_conn.pos[1] - child_conn.pos[1] + foff[1];
                            let ground_level_delta = if elem.projection == Projection::Rigid {
                                parent_piece.ground_level_delta - delta_y
                            } else {
                                1
                            };
                            let junction_y = if parent_piece.projection == Projection::Rigid {
                                parent_world_pos.y
                            } else if elem.projection == Projection::Rigid {
                                child_origin.y + child_conn.pos[1]
                            } else {
                                child_origin.y + child_conn.pos[1] + delta_y / 2
                            };
                            pieces[parent_idx].junctions.push(BlockPos::new(
                                target_world_pos.x,
                                junction_y - parent_conn.pos[1] + parent_piece.ground_level_delta,
                                target_world_pos.z,
                            ));
                            pieces.push(PlacedPiece {
                                template_id: child_tpl.id.clone(),
                                origin: child_origin,
                                rotation: rot,
                                projection: elem.projection,
                                processors: elem.processors.clone(),
                                bbox: child_bbox,
                                ground_level_delta,
                                junctions: vec![BlockPos::new(
                                    parent_world_pos.x,
                                    junction_y - child_conn.pos[1] + ground_level_delta,
                                    parent_world_pos.z,
                                )],
                            });
                            spaces.push(space);
                            queue.push_back((new_idx, depth + 1));
                            break 'candidate;
                        }
                    }
                }
            }
        }
    }

    Some(StructureStart {
        structure_id: def.id.clone(),
        origin_chunk: anchor,
        bbox: total_bbox,
        terrain_adaptation: def.terrain_adaptation,
        pieces,
    })
}

// JigsawPlacement reserves vertical space for templates reached by an
// inward-facing connector. The test is invariant under horizontal rotation.
fn expanded_height(pack: &JigsawPack, tpl: &StructureTemplate) -> i32 {
    let mut height = tpl.size[1];
    for j in &tpl.jigsaws {
        let step = j.front.offset();
        if !(0..3).all(|i| (0..tpl.size[i]).contains(&(j.pos[i] + step[i]))) {
            continue;
        }
        let Some(pool) = pack.pools.get(&normalize_id(&j.pool)) else {
            continue;
        };
        for p in std::iter::once(pool).chain(pack.pools.get(&normalize_id(&pool.fallback))) {
            for e in &p.elements {
                if let Some(t) = e.location.as_deref().and_then(|id| pack.load_template(id)) {
                    height = height.max(t.size[1] + 2);
                }
            }
        }
    }
    height
}

fn shuffle<T>(items: &mut [T], rng: &mut WorldgenRandom) {
    for i in (1..items.len()).rev() {
        items.swap(i, rng.next_u32_bounded((i + 1) as u32) as usize);
    }
}

fn shuffled_pool<'a>(pool: &'a TemplatePool, rng: &mut WorldgenRandom) -> Vec<&'a PoolElement> {
    let mut entries: Vec<_> = pool
        .elements
        .iter()
        .flat_map(|e| std::iter::repeat_n(e, e.weight as usize))
        .collect();
    shuffle(&mut entries, rng);
    entries
}

fn pick_weighted<'a>(
    elements: &'a [PoolElement],
    rng: &mut WorldgenRandom,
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
            let location = if elem_type.ends_with("feature_pool_element") {
                elem["feature"]
                    .as_str()
                    .map(|id| format!("feature:{}", normalize_id(id)))
            } else if elem_type.ends_with("empty_pool_element") {
                None
            } else {
                elem.get("location")
                    .and_then(Value::as_str)
                    .map(normalize_id)
            };
            elements.push(PoolElement {
                location,
                processors: elem["processors"].as_str().map(normalize_id),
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

fn collect_json_paths(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_json_paths(&path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("json") {
            out.push(path);
        }
    }
}

fn load_json_tree_parallel(root: &Path) -> Vec<(String, Value)> {
    let mut paths = Vec::new();
    collect_json_paths(root, &mut paths);
    paths.sort();
    paths
        .into_par_iter()
        .filter_map(|path| {
            let rel = path.strip_prefix(root).ok()?;
            let text = std::fs::read_to_string(&path).ok()?;
            let val = serde_json::from_str::<Value>(&text).ok()?;
            let id = rel.with_extension("").to_string_lossy().replace('\\', "/");
            Some((id, val))
        })
        .collect()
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
    fn savanna_start_matches_paper() {
        let pack = JigsawPack::load_from_datapack("assets/vanilla/26.3/data");
        let start = assemble_jigsaw_structure(
            &pack,
            "minecraft:village_savanna",
            100,
            BlockPos::new(112, 68, 0),
            |_, _| 68,
        )
        .unwrap();
        assert!(start.pieces[2].template_id.ends_with("streets/straight_02"));
        assert_eq!(
            start.pieces[2].rotation,
            StructureRotation::Counterclockwise90
        );
        assert!(start.pieces[9].template_id.ends_with("streets/straight_11"));
        assert_eq!(start.pieces[9].origin, BlockPos::new(121, 68, 4));
        assert!(
            start.pieces[0]
                .template_id
                .ends_with("savanna_meeting_point_3")
        );
        assert_eq!(
            start.pieces[0].bbox,
            BoundingBox::new(112, 68, 0, 120, 73, 10)
        );
    }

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
