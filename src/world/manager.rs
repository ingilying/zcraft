//! Async chunk manager with dedicated RegionFile I/O worker, concurrent load deduplication,
//! in-memory chunk cache, dirty-chunk flushing, and view-distance diff calculation.
//!
//! Inspired by Paper / Moonrise `RegionFileIOThread` and `ServerChunkCache`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, RwLock};

use bytes::Bytes;
use tokio::sync::{mpsc, oneshot};

use crate::core::ChunkPos;
use crate::nbt::NbtCompound;

use super::anti_xray::AntiXrayEngine;
use super::anvil::RegionStorage;
use super::chunk::{Chunk, OVERWORLD_SECTIONS};
use super::error::{Result, WorldError};
use super::generator::{ChunkGenerator, ChunkWgHeights};
use super::light::{ChunkBlockView, ChunkLightData, LightWorld};

type TerrainNotify = (Arc<Chunk>, Vec<oneshot::Sender<Arc<Chunk>>>);
type ChunkEncodeItem = (usize, ChunkPos, ChunkHandle, Vec<(ChunkPos, ChunkHandle)>);

/// Shared handle to a loaded chunk protected by a low-overhead synchronous `std::sync::RwLock`.
///
/// Chunk reads and writes are purely in-memory nanosecond operations and never cross `.await`
/// points, allowing synchronous per-tick caches (`TickChunkCache`) and Rayon region workers to
/// access block state data without Tokio async lock overhead.
pub type ChunkHandle = Arc<RwLock<Chunk>>;

/// Maximum number of `TERRAIN`-stage prototype chunks retained in memory for neighbor reuse.
const MAX_TERRAIN_CACHE_CHUNKS: usize = 2048;

/// Maximum number of border `ProtoChunk`s retained in the staged `Terrain -> Features -> Full` cache.
const MAX_PROTO_CACHE_CHUNKS: usize = 2048;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ProtoStatus {
    Terrain,
    Features,
}

#[derive(Clone)]
struct ProtoChunk {
    chunk: Chunk,
    status: ProtoStatus,
    heights: ChunkWgHeights,
    seq: u64,
}

/// Bounded LRU cache of border prototype chunks (`Terrain` and `Features`) waiting for all
/// 3×3 neighbors to finish `Features` before promotion to `Full`.
#[derive(Default)]
struct ProtoCache {
    map: HashMap<ChunkPos, ProtoChunk>,
    order: VecDeque<(ChunkPos, u64)>,
    next_seq: u64,
}

impl ProtoCache {
    fn insert(&mut self, pos: ChunkPos, mut pc: ProtoChunk) {
        self.next_seq = self.next_seq.wrapping_add(1);
        pc.seq = self.next_seq;
        self.map.insert(pos, pc);
        self.order.push_back((pos, self.next_seq));
    }

    fn evict_excess(&mut self, max_chunks: usize) {
        while self.map.len() > max_chunks {
            let Some((pos, seq)) = self.order.pop_front() else {
                break;
            };
            if self.map.get(&pos).is_some_and(|p| p.seq == seq) {
                self.map.remove(&pos);
            }
        }
        // Compact stale queue entries if the queue grows well past live map size.
        if self.order.len() > max_chunks * 4 + 256 {
            self.order
                .retain(|(pos, seq)| self.map.get(pos).is_some_and(|p| p.seq == *seq));
        }
    }
}

/// Bounded FIFO cache of immutable `TERRAIN`-stage chunks shared across neighboring chunks'
/// feature decoration passes (eliminates 5×5 / 3×3 redundant 3D noise evaluation).
#[derive(Default)]
struct TerrainCache {
    map: HashMap<ChunkPos, Arc<Chunk>>,
    order: VecDeque<ChunkPos>,
}

impl TerrainCache {
    fn get(&self, pos: ChunkPos) -> Option<Arc<Chunk>> {
        self.map.get(&pos).cloned()
    }

    fn insert(&mut self, pos: ChunkPos, chunk: Arc<Chunk>) {
        if let std::collections::hash_map::Entry::Vacant(e) = self.map.entry(pos) {
            e.insert(chunk);
            self.order.push_back(pos);
            while self.map.len() > MAX_TERRAIN_CACHE_CHUNKS {
                if let Some(oldest) = self.order.pop_front() {
                    self.map.remove(&oldest);
                } else {
                    break;
                }
            }
        }
    }
}

enum IoCommand {
    Load {
        pos: ChunkPos,
        reply: oneshot::Sender<Result<Option<Chunk>>>,
    },
    LoadBatch {
        positions: Vec<ChunkPos>,
        reply: oneshot::Sender<Vec<(ChunkPos, Result<Option<Chunk>>)>>,
    },
    Save {
        chunk: Box<Chunk>,
        reply: oneshot::Sender<Result<()>>,
    },
    Shutdown,
}

struct IoWorker {
    tx: mpsc::UnboundedSender<IoCommand>,
}

impl IoWorker {
    fn spawn(region_dir: PathBuf, section_count: usize, has_skylight: bool) -> Result<Self> {
        let mut storage =
            RegionStorage::open(&region_dir)?.with_dimension_layout(section_count, has_skylight);
        let (tx, mut rx) = mpsc::unbounded_channel::<IoCommand>();

        std::thread::Builder::new()
            .name("zcraft-region-io".to_owned())
            .spawn(move || {
                while let Some(cmd) = rx.blocking_recv() {
                    match cmd {
                        IoCommand::Load { pos, reply } => {
                            let _ = reply.send(storage.load_chunk(pos));
                        }
                        IoCommand::LoadBatch { positions, reply } => {
                            let mut out = Vec::with_capacity(positions.len());
                            for pos in positions {
                                out.push((pos, storage.load_chunk(pos)));
                            }
                            let _ = reply.send(out);
                        }
                        IoCommand::Save { chunk, reply } => {
                            let _ = reply.send(storage.save_chunk(&chunk));
                        }
                        IoCommand::Shutdown => break,
                    }
                }
            })
            .map_err(WorldError::Io)?;

        Ok(Self { tx })
    }

    async fn load(&self, pos: ChunkPos) -> Result<Option<Chunk>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(IoCommand::Load {
                pos,
                reply: reply_tx,
            })
            .map_err(|_| {
                WorldError::Io(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "region I/O worker stopped",
                ))
            })?;
        reply_rx.await.map_err(|_| {
            WorldError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "region I/O worker dropped reply",
            ))
        })?
    }

    async fn load_batch(
        &self,
        positions: Vec<ChunkPos>,
    ) -> Result<Vec<(ChunkPos, Result<Option<Chunk>>)>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(IoCommand::LoadBatch {
                positions,
                reply: reply_tx,
            })
            .map_err(|_| {
                WorldError::Io(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "region I/O worker stopped",
                ))
            })?;
        reply_rx.await.map_err(|_| {
            WorldError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "region I/O worker dropped reply",
            ))
        })
    }

    async fn save(&self, chunk: Chunk) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(IoCommand::Save {
                chunk: Box::new(chunk),
                reply: reply_tx,
            })
            .map_err(|_| {
                WorldError::Io(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "region I/O worker stopped",
                ))
            })?;
        reply_rx.await.map_err(|_| {
            WorldError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "region I/O worker dropped reply",
            ))
        })?
    }

    fn shutdown(&self) {
        let _ = self.tx.send(IoCommand::Shutdown);
    }
}

/// Async chunk manager handling caching, staged terrain reuse, deduplicated loading/generation,
/// and disk persistence.
pub struct ChunkManager {
    pending_pistons: StdMutex<Vec<crate::core::BlockPos>>,
    chunks: RwLock<HashMap<ChunkPos, ChunkHandle>>,
    in_flight: StdMutex<HashMap<ChunkPos, Vec<oneshot::Sender<Result<ChunkHandle>>>>>,
    terrain_cache: RwLock<TerrainCache>,
    terrain_in_flight: StdMutex<HashMap<ChunkPos, Vec<oneshot::Sender<Arc<Chunk>>>>>,
    proto_cache: StdMutex<ProtoCache>,
    proto_stage_lock: tokio::sync::Mutex<()>,
    generator: Arc<dyn ChunkGenerator>,
    io: Option<IoWorker>,
    anti_xray: Option<Arc<AntiXrayEngine>>,
}

impl ChunkManager {
    pub(crate) fn queue_piston(&self, pos: crate::core::BlockPos) {
        self.pending_pistons.lock().unwrap().push(pos);
    }

    pub(crate) fn take_pistons(&self) -> Vec<crate::core::BlockPos> {
        std::mem::take(&mut *self.pending_pistons.lock().unwrap())
    }

    fn register_pistons(&self, chunk: &Chunk) {
        if !chunk.piston_destinations.is_empty() {
            self.pending_pistons
                .lock()
                .unwrap()
                .extend(chunk.piston_destinations.keys().copied());
        }
    }

    /// Creates an in-memory-only `ChunkManager` (no disk persistence).
    pub fn in_memory(generator: Arc<dyn ChunkGenerator>) -> Self {
        Self {
            pending_pistons: StdMutex::default(),
            chunks: RwLock::new(HashMap::new()),
            in_flight: StdMutex::new(HashMap::new()),
            terrain_cache: RwLock::new(TerrainCache::default()),
            terrain_in_flight: StdMutex::new(HashMap::new()),
            proto_cache: StdMutex::new(ProtoCache::default()),
            proto_stage_lock: tokio::sync::Mutex::new(()),
            generator,
            io: None,
            anti_xray: None,
        }
    }

    /// Creates a disk-backed `ChunkManager` reading/writing `.mca` files in `region_dir`
    /// on a dedicated background I/O thread (defaults to Overworld 24 sections + skylight).
    pub fn with_region_dir(
        region_dir: PathBuf,
        generator: Arc<dyn ChunkGenerator>,
    ) -> Result<Self> {
        Self::with_region_dir_layout(region_dir, generator, OVERWORLD_SECTIONS, true)
    }

    /// Creates a disk-backed `ChunkManager` with explicit dimension section count and skylight flag.
    pub fn with_region_dir_layout(
        region_dir: PathBuf,
        generator: Arc<dyn ChunkGenerator>,
        section_count: usize,
        has_skylight: bool,
    ) -> Result<Self> {
        let io = IoWorker::spawn(region_dir, section_count, has_skylight)?;
        Ok(Self {
            pending_pistons: StdMutex::default(),
            chunks: RwLock::new(HashMap::new()),
            in_flight: StdMutex::new(HashMap::new()),
            terrain_cache: RwLock::new(TerrainCache::default()),
            terrain_in_flight: StdMutex::new(HashMap::new()),
            proto_cache: StdMutex::new(ProtoCache::default()),
            proto_stage_lock: tokio::sync::Mutex::new(()),
            generator,
            io: Some(io),
            anti_xray: None,
        })
    }

    /// Enables Anti-Xray obfuscation of outgoing chunk packets for this manager's dimension.
    pub fn with_anti_xray(mut self, engine: AntiXrayEngine) -> Self {
        self.anti_xray = engine.is_enabled().then(|| Arc::new(engine));
        self
    }

    /// Returns the chunk generator backing this manager (used for world spawn queries).
    pub fn generator(&self) -> &Arc<dyn ChunkGenerator> {
        &self.generator
    }

    /// Returns a handle to `pos` if already loaded in memory (without triggering disk/gen I/O).
    pub fn get_loaded_sync(&self, pos: ChunkPos) -> Option<ChunkHandle> {
        self.chunks
            .read()
            .expect("chunks lock poisoned")
            .get(&pos)
            .cloned()
    }

    /// Read existing terrain for a portal lookup without generating missing chunks
    /// or admitting the entire search window to the live chunk cache.
    pub(crate) async fn existing_for_search(
        &self,
        positions: &[ChunkPos],
    ) -> Result<Vec<ChunkHandle>> {
        let mut handles = Vec::new();
        let mut missing = Vec::new();
        for &pos in positions {
            if let Some(chunk) = self.get_loaded_sync(pos) {
                handles.push(chunk);
            } else {
                missing.push(pos);
            }
        }
        if !missing.is_empty()
            && let Some(io) = &self.io
        {
            for (pos, result) in io.load_batch(missing).await? {
                if let Some(live) = self.get_loaded_sync(pos) {
                    handles.push(live);
                } else if let Some(chunk) = result? {
                    handles.push(Arc::new(RwLock::new(chunk)));
                }
            }
        }
        Ok(handles)
    }

    /// Returns a snapshot of all currently loaded chunk handles for synchronous tick caching.
    pub fn snapshot_loaded_handles(&self) -> HashMap<ChunkPos, ChunkHandle> {
        self.chunks.read().expect("chunks lock poisoned").clone()
    }

    /// Synchronous count of chunks currently held in memory.
    pub fn loaded_chunk_count_sync(&self) -> usize {
        self.chunks.read().expect("chunks lock poisoned").len()
    }

    /// Synchronous list of positions currently held in the in-memory cache.
    pub fn loaded_positions_sync(&self) -> Vec<ChunkPos> {
        self.chunks
            .read()
            .expect("chunks lock poisoned")
            .keys()
            .copied()
            .collect()
    }

    /// Returns a handle to `pos` if already loaded in memory (without triggering disk/gen I/O).
    pub async fn get_loaded(&self, pos: ChunkPos) -> Option<ChunkHandle> {
        self.get_loaded_sync(pos)
    }

    /// Anti-Xray engine of this manager's dimension, if enabled.
    pub fn anti_xray(&self) -> Option<&Arc<AntiXrayEngine>> {
        self.anti_xray.as_ref()
    }

    /// Returns already-loaded chunk handles within `radius` chunks (Chebyshev) of `center`
    /// (including `center`), sorted by position so locks are always taken in one global order.
    fn loaded_around_sync(&self, center: ChunkPos, radius: i32) -> Vec<(ChunkPos, ChunkHandle)> {
        let guard = self.chunks.read().expect("chunks lock poisoned");
        let mut out = Vec::new();
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                let pos = ChunkPos::new(center.x + dx, center.z + dz);
                if let Some(handle) = guard.get(&pos) {
                    out.push((pos, Arc::clone(handle)));
                }
            }
        }
        out.sort_by_key(|(p, _)| (p.x, p.z));
        out
    }

    /// Returns `true` if `pos` is currently loaded in memory.
    pub fn is_loaded_sync(&self, pos: ChunkPos) -> bool {
        self.chunks
            .read()
            .expect("chunks lock poisoned")
            .contains_key(&pos)
    }

    /// Returns `true` if `pos` is currently being loaded or generated by a background task.
    pub fn is_in_flight_sync(&self, pos: ChunkPos) -> bool {
        self.in_flight
            .lock()
            .expect("in_flight lock poisoned")
            .contains_key(&pos)
    }

    /// Returns `true` if every chunk within Chebyshev `radius` of `center` (inclusive) is loaded.
    /// Mirrors Paper/Moonrise `areNeighboursGenerated(x, z, radius)` before sending chunks to clients.
    pub fn are_neighbours_loaded_sync(&self, center: ChunkPos, radius: i32) -> bool {
        let guard = self.chunks.read().expect("chunks lock poisoned");
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                if !guard.contains_key(&ChunkPos::new(center.x + dx, center.z + dz)) {
                    return false;
                }
            }
        }
        true
    }

    /// Ensures `TERRAIN`-stage chunks for all `positions` are present in `terrain_cache`,
    /// deduplicating concurrent requests and computing missing terrain in parallel on Rayon.
    async fn ensure_terrain_loaded(&self, positions: &[ChunkPos]) -> HashMap<ChunkPos, Arc<Chunk>> {
        let mut unique: Vec<ChunkPos> = Vec::with_capacity(positions.len());
        let mut seen: HashSet<ChunkPos> = HashSet::with_capacity(positions.len());
        for &pos in positions {
            if seen.insert(pos) {
                unique.push(pos);
            }
        }

        let mut result: HashMap<ChunkPos, Arc<Chunk>> = HashMap::with_capacity(unique.len());
        let mut missing: Vec<ChunkPos> = Vec::new();
        {
            let cache = self
                .terrain_cache
                .read()
                .expect("terrain_cache lock poisoned");
            for pos in unique {
                if let Some(chunk) = cache.get(pos) {
                    result.insert(pos, chunk);
                } else {
                    missing.push(pos);
                }
            }
        }

        if missing.is_empty() {
            return result;
        }

        let mut waiting: Vec<(ChunkPos, oneshot::Receiver<Arc<Chunk>>)> = Vec::new();
        let mut to_compute: Vec<ChunkPos> = Vec::new();
        {
            let mut inflight = self
                .terrain_in_flight
                .lock()
                .expect("terrain_in_flight lock poisoned");
            let cache = self
                .terrain_cache
                .read()
                .expect("terrain_cache lock poisoned");
            for pos in missing {
                if let Some(chunk) = cache.get(pos) {
                    result.insert(pos, chunk);
                } else if let Some(waiters) = inflight.get_mut(&pos) {
                    let (tx, rx) = oneshot::channel();
                    waiters.push(tx);
                    waiting.push((pos, rx));
                } else {
                    inflight.insert(pos, Vec::new());
                    to_compute.push(pos);
                }
            }
        }

        if !to_compute.is_empty() {
            let generator = Arc::clone(&self.generator);
            let computed: Vec<(ChunkPos, Arc<Chunk>)> = tokio::task::spawn_blocking(move || {
                use rayon::prelude::*;
                to_compute
                    .into_par_iter()
                    .map(|pos| (pos, Arc::new(generator.generate_terrain(pos))))
                    .collect()
            })
            .await
            .unwrap_or_default();

            {
                let mut cache = self
                    .terrain_cache
                    .write()
                    .expect("terrain_cache lock poisoned");
                for (pos, chunk) in &computed {
                    cache.insert(*pos, Arc::clone(chunk));
                }
            }

            let mut to_notify: Vec<TerrainNotify> = Vec::with_capacity(computed.len());
            {
                let mut inflight = self
                    .terrain_in_flight
                    .lock()
                    .expect("terrain_in_flight lock poisoned");
                for (pos, chunk) in computed {
                    if let Some(waiters) = inflight.remove(&pos)
                        && !waiters.is_empty()
                    {
                        to_notify.push((Arc::clone(&chunk), waiters));
                    }
                    result.insert(pos, chunk);
                }
            }
            for (chunk, waiters) in to_notify {
                for tx in waiters {
                    let _ = tx.send(Arc::clone(&chunk));
                }
            }
        }

        for (pos, rx) in waiting {
            if let Ok(chunk) = rx.await {
                result.insert(pos, chunk);
            } else {
                // Fallback if the peer task was cancelled before notifying
                let generator = Arc::clone(&self.generator);
                if let Ok(chunk) =
                    tokio::task::spawn_blocking(move || Arc::new(generator.generate_terrain(pos)))
                        .await
                {
                    result.insert(pos, chunk);
                }
            }
        }

        result
    }

    /// Generates all `targets` via the staged `Terrain -> Features -> Full` prototype pipeline
    /// using 3×3 checkerboard coloring (`(cx.rem_euclid(3), cz.rem_euclid(3))`) so each chunk
    /// runs `decorate_single_chunk` at most once across its entire lifetime (eliminating 9×
    /// redundant decoration) while preserving full 3×3 cross-chunk feature spillovers.
    async fn generate_staged_batch(&self, targets: &[ChunkPos]) -> Vec<(ChunkPos, Chunk)> {
        if targets.is_empty() {
            return Vec::new();
        }
        let _stage_guard = self.proto_stage_lock.lock().await;

        let mut features_needed: Vec<ChunkPos> = Vec::new();
        let mut features_seen: HashSet<ChunkPos> = HashSet::new();
        let mut terrain_needed: Vec<ChunkPos> = Vec::new();
        let mut terrain_seen: HashSet<ChunkPos> = HashSet::new();
        let mut full_context_chunks: HashMap<ChunkPos, ProtoChunk> = HashMap::new();
        let mut checked_out: HashMap<ChunkPos, ProtoChunk> = HashMap::new();

        {
            let full_chunks = self.chunks.read().expect("chunks lock poisoned");
            let mut proto = self.proto_cache.lock().expect("proto_cache lock poisoned");

            // 1. Every chunk in `targets ± 1` must complete `Features` so all spillovers
            //    into every target chunk are applied before promotion to `Full`.
            for &target in targets {
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        let nb = ChunkPos::new(target.x + dx, target.z + dz);
                        if !features_seen.insert(nb) || full_chunks.contains_key(&nb) {
                            continue;
                        }
                        let already_featured = proto
                            .map
                            .get(&nb)
                            .is_some_and(|p| p.status == ProtoStatus::Features);
                        if !already_featured {
                            features_needed.push(nb);
                        }
                    }
                }
            }

            // 2. Gather every chunk touched by `features_needed ± 1` (plus `targets`).
            let mut needed_positions: HashSet<ChunkPos> =
                HashSet::with_capacity(features_needed.len() * 2 + targets.len());
            for &t in targets {
                needed_positions.insert(t);
            }
            for &fc in &features_needed {
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        needed_positions.insert(ChunkPos::new(fc.x + dx, fc.z + dz));
                    }
                }
            }

            for pos in needed_positions {
                if let Some(pc) = proto.map.remove(&pos) {
                    checked_out.insert(pos, pc);
                } else if let Some(handle) = full_chunks.get(&pos) {
                    // Read-only context copy for an already-`Full` chunk (e.g. loaded from disk
                    // or previously promoted before proto eviction); writes to it are discarded.
                    let cloned = handle.read().expect("chunk lock poisoned").clone();
                    let heights = ChunkWgHeights::from_chunk(&cloned);
                    full_context_chunks.insert(
                        pos,
                        ProtoChunk {
                            chunk: cloned,
                            status: ProtoStatus::Features,
                            heights,
                            seq: 0,
                        },
                    );
                } else if terrain_seen.insert(pos) {
                    terrain_needed.push(pos);
                }
            }
        }

        let generator = Arc::clone(&self.generator);
        let targets_owned = targets.to_vec();
        let (finalized, remaining_proto) = tokio::task::spawn_blocking(move || {
            use rayon::prelude::*;

            // 3. Generate missing `Terrain` prototype chunks + `TERRAIN`-stage heightmaps in parallel.
            if !terrain_needed.is_empty() {
                let generated_terrain: Vec<(ChunkPos, ProtoChunk)> = terrain_needed
                    .into_par_iter()
                    .map(|pos| {
                        let chunk = generator.generate_terrain(pos);
                        let heights = ChunkWgHeights::from_chunk(&chunk);
                        (
                            pos,
                            ProtoChunk {
                                chunk,
                                status: ProtoStatus::Terrain,
                                heights,
                                seq: 0,
                            },
                        )
                    })
                    .collect();
                for (pos, pc) in generated_terrain {
                    checked_out.insert(pos, pc);
                }
            }

            // 4. Partition `features_needed` into 9 disjoint 3×3 checkerboard phases.
            let mut phases: [Vec<ChunkPos>; 9] = std::array::from_fn(|_| Vec::new());
            for pos in features_needed {
                let phase = (pos.z.rem_euclid(3) * 3 + pos.x.rem_euclid(3)) as usize;
                phases[phase].push(pos);
            }
            for phase in &mut phases {
                phase.sort_unstable_by_key(|p| (p.z, p.x));
            }

            // 5. Run all 9 checkerboard phases; within each phase every center's 3×3 grid is
            //    disjoint and runs lock-free in parallel on Rayon.
            for phase in phases {
                if phase.is_empty() {
                    continue;
                }
                let mut bundles = Vec::with_capacity(phase.len());
                for center in phase {
                    let mut grid = Vec::with_capacity(9);
                    let mut meta = Vec::with_capacity(9);
                    let mut ws_48 = vec![0i32; 48 * 48];
                    let mut of_48 = vec![0i32; 48 * 48];
                    for dz in -1..=1 {
                        let gz = (dz + 1) as usize;
                        for dx in -1..=1 {
                            let gx = (dx + 1) as usize;
                            let nb = ChunkPos::new(center.x + dx, center.z + dz);
                            let (pc, owned) = if let Some(pc) = checked_out.remove(&nb) {
                                (pc, true)
                            } else if let Some(ctx_pc) = full_context_chunks.get(&nb) {
                                (ctx_pc.clone(), false)
                            } else {
                                let chunk = generator.generate_terrain(nb);
                                let heights = ChunkWgHeights::from_chunk(&chunk);
                                (
                                    ProtoChunk {
                                        chunk,
                                        status: ProtoStatus::Terrain,
                                        heights,
                                        seq: 0,
                                    },
                                    true,
                                )
                            };
                            for lz in 0..16usize {
                                let dst_row = (gz * 16 + lz) * 48 + gx * 16;
                                let src_row = lz * 16;
                                ws_48[dst_row..dst_row + 16].copy_from_slice(
                                    &pc.heights.world_surface_wg[src_row..src_row + 16],
                                );
                                of_48[dst_row..dst_row + 16].copy_from_slice(
                                    &pc.heights.ocean_floor_wg[src_row..src_row + 16],
                                );
                            }
                            grid.push(pc.chunk);
                            meta.push((nb, pc.status, pc.heights, owned));
                        }
                    }
                    bundles.push((center, grid, meta, ws_48, of_48));
                }

                let decorated: Vec<_> = bundles
                    .into_par_iter()
                    .map(|(center, mut grid, meta, ws_48, of_48)| {
                        generator.decorate_single_chunk(center, &mut grid, &ws_48, &of_48);
                        (center, grid, meta)
                    })
                    .collect();

                for (center, grid, meta) in decorated {
                    for (chunk, (nb, status, heights, owned)) in grid.into_iter().zip(meta) {
                        if owned {
                            let new_status = if nb == center {
                                ProtoStatus::Features
                            } else {
                                status
                            };
                            checked_out.insert(
                                nb,
                                ProtoChunk {
                                    chunk,
                                    status: new_status,
                                    heights,
                                    seq: 0,
                                },
                            );
                        }
                    }
                }
            }

            // 6. Remove completed targets for promotion to `Full` and finalize in parallel.
            let mut to_finalize = Vec::with_capacity(targets_owned.len());
            for pos in targets_owned {
                if let Some(pc) = checked_out.remove(&pos) {
                    to_finalize.push((pos, pc.chunk));
                }
            }
            let finalized: Vec<(ChunkPos, Chunk)> = to_finalize
                .into_par_iter()
                .map(|(pos, mut chunk)| {
                    generator.finalize_full_chunk(&mut chunk);
                    (pos, chunk)
                })
                .collect();

            (finalized, checked_out)
        })
        .await
        .unwrap_or_default();

        // 7. Return remaining border prototypes (`Terrain` / `Features`) with bounded LRU eviction.
        {
            let mut proto = self.proto_cache.lock().expect("proto_cache lock poisoned");
            for (pos, pc) in remaining_proto {
                proto.insert(pos, pc);
            }
            proto.evict_excess(MAX_PROTO_CACHE_CHUNKS);
        }

        finalized
    }

    /// Generates all uncached chunks in `positions` in parallel across Rayon worker threads
    /// using the staged `TERRAIN` cache and `in_flight` deduplication.
    pub async fn preload_chunks_parallel(&self, positions: &[ChunkPos]) -> usize {
        self.ensure_tickets_loaded(positions).await
    }

    /// Fires a non-blocking background task to load/generate any uncached, non-in-flight chunks
    /// in `positions`. Returns immediately without blocking the caller or tick loop.
    pub fn schedule_chunks_background(self: &Arc<Self>, positions: Vec<ChunkPos>) {
        if positions.is_empty() {
            return;
        }
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            let _ = mgr.ensure_tickets_loaded(&positions).await;
        });
    }

    /// Streams distance-ordered `positions` in small micro-batches of `micro_batch_size` chunks,
    /// committing each micro-batch into `self.chunks` immediately so nearby chunks begin lighting
    /// and packet delivery without waiting for outer rings. Before each micro-batch, positions
    /// where `keep(pos)` returns `false` (e.g. player flew away) are skipped.
    pub fn schedule_chunks_streaming<F>(
        self: &Arc<Self>,
        positions: Vec<ChunkPos>,
        micro_batch_size: usize,
        keep: F,
    ) where
        F: Fn(ChunkPos) -> bool + Send + Sync + 'static,
    {
        if positions.is_empty() {
            return;
        }
        let batch_size = micro_batch_size.max(1);
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            for chunk_slice in positions.chunks(batch_size) {
                let batch: Vec<ChunkPos> = chunk_slice
                    .iter()
                    .copied()
                    .filter(|&pos| keep(pos) && !mgr.is_loaded_sync(pos))
                    .collect();
                if !batch.is_empty() {
                    let _ = mgr.ensure_tickets_loaded(&batch).await;
                }
            }
        });
    }

    /// Inserts a completed batch of chunks into `self.chunks`, releases their `in_flight`
    /// waiters immediately, and invalidates cached packets of already-loaded 3×3 neighbors.
    fn commit_loaded_chunks(&self, batch: Vec<(ChunkPos, Chunk)>) -> usize {
        if batch.is_empty() {
            return 0;
        }
        let total = batch.len();
        let mut inserted: Vec<(ChunkPos, ChunkHandle)> = Vec::with_capacity(total);
        let mut inserted_positions: HashSet<ChunkPos> = HashSet::with_capacity(total);
        let mut stale_neighbours: Vec<(ChunkPos, ChunkHandle)> = Vec::new();
        {
            let mut guard = self.chunks.write().expect("chunks lock poisoned");
            for (pos, chunk) in batch {
                let handle = match guard.entry(pos) {
                    std::collections::hash_map::Entry::Vacant(e) => {
                        self.register_pistons(&chunk);
                        let h = Arc::new(RwLock::new(chunk));
                        e.insert(Arc::clone(&h));
                        inserted_positions.insert(pos);
                        h
                    }
                    std::collections::hash_map::Entry::Occupied(e) => Arc::clone(e.get()),
                };
                inserted.push((pos, handle));
            }
            let mut seen = HashSet::new();
            for &pos in &inserted_positions {
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        if dx == 0 && dz == 0 {
                            continue;
                        }
                        let nb = ChunkPos::new(pos.x + dx, pos.z + dz);
                        if !inserted_positions.contains(&nb)
                            && seen.insert(nb)
                            && let Some(handle) = guard.get(&nb)
                        {
                            stale_neighbours.push((nb, Arc::clone(handle)));
                        }
                    }
                }
            }
        }

        // Release `in_flight` entries and notify any concurrent `get_or_load_chunk` waiters.
        let mut notifications: Vec<(ChunkHandle, Vec<oneshot::Sender<Result<ChunkHandle>>>)> =
            Vec::new();
        {
            let mut inflight = self.in_flight.lock().expect("in_flight lock poisoned");
            for (pos, handle) in inserted {
                if let Some(waiters) = inflight.remove(&pos)
                    && !waiters.is_empty()
                {
                    notifications.push((handle, waiters));
                }
            }
        }
        for (handle, waiters) in notifications {
            for tx in waiters {
                let _ = tx.send(Ok(Arc::clone(&handle)));
            }
        }

        stale_neighbours.sort_by_key(|(p, _)| (p.x, p.z));
        for (_, handle) in stale_neighbours {
            handle
                .write()
                .expect("chunk lock poisoned")
                .invalidate_cached_packet();
        }
        inserted_positions.len()
    }

    /// Ensures all `positions` are loaded in memory using a deduplicated two-stage pipeline:
    /// 1. Claims uncached, non-in-flight chunks in `self.in_flight` (preventing duplicate work).
    /// 2. Batch-checks disk storage (`IoWorker::load_batch`) for claimed chunks.
    /// 3. Pre-computes/reuses cached `TERRAIN`-stage neighbor chunks on Rayon, then runs
    ///    feature decoration in parallel on Rayon without blocking Tokio workers.
    ///
    /// Chunks already being loaded/generated by another caller are awaited instead of being
    /// skipped, so when this future resolves every requested position is resident in memory.
    ///
    /// Returns the number of newly loaded or generated chunks inserted by this call.
    pub async fn ensure_tickets_loaded(&self, positions: &[ChunkPos]) -> usize {
        let mut claimed: Vec<ChunkPos> = Vec::new();
        let mut waiting: Vec<(ChunkPos, oneshot::Receiver<Result<ChunkHandle>>)> = Vec::new();
        {
            let mut seen = HashSet::with_capacity(positions.len());
            let chunks = self.chunks.read().expect("chunks lock poisoned");
            let mut inflight = self.in_flight.lock().expect("in_flight lock poisoned");
            for &pos in positions {
                if !seen.insert(pos) || chunks.contains_key(&pos) {
                    continue;
                }
                if let Some(waiters) = inflight.get_mut(&pos) {
                    let (tx, rx) = oneshot::channel();
                    waiters.push(tx);
                    waiting.push((pos, rx));
                    continue;
                }
                inflight.insert(pos, Vec::new());
                claimed.push(pos);
            }
        }
        if claimed.is_empty() && waiting.is_empty() {
            return 0;
        }

        let mut loaded_from_disk: Vec<(ChunkPos, Chunk)> = Vec::new();
        let mut to_generate: Vec<ChunkPos> = Vec::new();

        if !claimed.is_empty() {
            if let Some(io) = &self.io {
                match io.load_batch(claimed.clone()).await {
                    Ok(results) => {
                        for (pos, res) in results {
                            match res {
                                Ok(Some(chunk)) => loaded_from_disk.push((pos, chunk)),
                                _ => to_generate.push(pos),
                            }
                        }
                    }
                    Err(_) => {
                        to_generate = claimed;
                    }
                }
            } else {
                to_generate = claimed;
            }
        }

        // Commit disk-hit chunks into `self.chunks` immediately so players receive saved chunks
        // without waiting behind newly generated siblings in the same batch.
        let mut newly_inserted = self.commit_loaded_chunks(loaded_from_disk);

        let generated: Vec<(ChunkPos, Chunk)> = if to_generate.is_empty() {
            Vec::new()
        } else if self.generator.supports_staged_decoration() {
            self.generate_staged_batch(&to_generate).await
        } else {
            let max_radius = to_generate
                .iter()
                .map(|&p| self.generator.terrain_radius_at(p))
                .max()
                .unwrap_or(0);
            if max_radius > 0 {
                let mut terrain_needed: Vec<ChunkPos> =
                    Vec::with_capacity(to_generate.len() * ((2 * max_radius + 1) as usize));
                for &pos in &to_generate {
                    let r = self.generator.terrain_radius_at(pos);
                    for dz in -r..=r {
                        for dx in -r..=r {
                            terrain_needed.push(ChunkPos::new(pos.x + dx, pos.z + dz));
                        }
                    }
                }
                let terrain_map = Arc::new(self.ensure_terrain_loaded(&terrain_needed).await);
                let generator = Arc::clone(&self.generator);
                tokio::task::spawn_blocking(move || {
                    use rayon::prelude::*;
                    to_generate
                        .into_par_iter()
                        .map(|pos| {
                            let chunk = generator.generate_chunk_with_terrain(pos, &|p| {
                                terrain_map
                                    .get(&p)
                                    .cloned()
                                    .unwrap_or_else(|| Arc::new(generator.generate_terrain(p)))
                            });
                            (pos, chunk)
                        })
                        .collect()
                })
                .await
                .unwrap_or_default()
            } else {
                let generator = Arc::clone(&self.generator);
                tokio::task::spawn_blocking(move || {
                    use rayon::prelude::*;
                    to_generate
                        .into_par_iter()
                        .map(|pos| (pos, generator.generate_chunk(pos)))
                        .collect()
                })
                .await
                .unwrap_or_default()
            }
        };

        newly_inserted += self.commit_loaded_chunks(generated);

        // Await chunks another caller was already loading/generating (after notifying our own
        // waiters, so concurrent callers can never deadlock on each other's claims).
        for (pos, rx) in waiting {
            match rx.await {
                Ok(Ok(_handle)) => {}
                // Owner was cancelled or failed after claiming: load it ourselves.
                _ => {
                    let _ = self.get_or_load_chunk(pos).await;
                }
            }
        }

        newly_inserted
    }

    /// Returns a loaded chunk immediately if cached, or loads it from disk / generates it
    /// asynchronously without blocking the caller's executor. Concurrent requests for the
    /// same `ChunkPos` are deduplicated into a single load/generation task.
    pub async fn get_or_load_chunk(&self, pos: ChunkPos) -> Result<ChunkHandle> {
        // 1. Fast path: already cached
        if let Some(handle) = self.get_loaded_sync(pos) {
            return Ok(handle);
        }

        // 2. Deduplication check
        let waiter_rx = {
            let mut inflight = self.in_flight.lock().expect("in_flight lock poisoned");
            // Re-check cache under lock to avoid race with just-finished load
            if let Some(handle) = self.get_loaded_sync(pos) {
                return Ok(handle);
            }
            if let Some(waiters) = inflight.get_mut(&pos) {
                let (tx, rx) = oneshot::channel();
                waiters.push(tx);
                Some(rx)
            } else {
                inflight.insert(pos, Vec::new());
                None
            }
        };

        if let Some(rx) = waiter_rx {
            return rx.await.map_err(|_| {
                WorldError::Io(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "chunk load waiter cancelled",
                ))
            })?;
        }

        // 3. We own the load/generation for `pos`
        let loaded = self.load_or_generate(pos).await;

        let result = match loaded {
            Ok(chunk) => {
                let mut chunks = self.chunks.write().expect("chunks lock poisoned");
                self.register_pistons(&chunk);
                let handle = Arc::new(RwLock::new(chunk));
                chunks.insert(pos, Arc::clone(&handle));
                Ok(handle)
            }
            Err(e) => Err(e),
        };

        // 4. Notify all deduplicated waiters
        let waiters = self
            .in_flight
            .lock()
            .expect("in_flight lock poisoned")
            .remove(&pos)
            .unwrap_or_default();
        match &result {
            Ok(handle) => {
                for tx in waiters {
                    let _ = tx.send(Ok(Arc::clone(handle)));
                }
            }
            Err(err) => {
                let msg = err.to_string();
                for tx in waiters {
                    let _ = tx.send(Err(WorldError::InvalidAnvilNbt(msg.clone())));
                }
            }
        }

        if result.is_ok() {
            self.invalidate_neighbours(pos);
        }

        result
    }

    /// Drops cached chunk packets of the eight neighbours of `pos`; a freshly loaded chunk can
    /// change their border block light and Anti-Xray exposure.
    fn invalidate_neighbours(&self, pos: ChunkPos) {
        let mut neighbours: Vec<(ChunkPos, ChunkHandle)> = {
            let guard = self.chunks.read().expect("chunks lock poisoned");
            (-1..=1)
                .flat_map(|dz| (-1..=1).map(move |dx| ChunkPos::new(pos.x + dx, pos.z + dz)))
                .filter(|p| *p != pos)
                .filter_map(|p| guard.get(&p).cloned().map(|h| (p, h)))
                .collect()
        };
        neighbours.sort_by_key(|(p, _)| (p.x, p.z));
        for (_, handle) in neighbours {
            handle
                .write()
                .expect("chunk lock poisoned")
                .invalidate_cached_packet();
        }
    }

    async fn load_or_generate(&self, pos: ChunkPos) -> Result<Chunk> {
        if let Some(io) = &self.io
            && let Some(disk_chunk) = io.load(pos).await?
        {
            return Ok(disk_chunk);
        }

        if self.generator.supports_staged_decoration() {
            let mut batch = self.generate_staged_batch(&[pos]).await;
            if let Some((_, chunk)) = batch.pop() {
                return Ok(chunk);
            }
        }

        let radius = self.generator.terrain_radius_at(pos);
        if radius > 0 {
            let mut terrain_needed =
                Vec::with_capacity(((2 * radius + 1) * (2 * radius + 1)) as usize);
            for dz in -radius..=radius {
                for dx in -radius..=radius {
                    terrain_needed.push(ChunkPos::new(pos.x + dx, pos.z + dz));
                }
            }
            let terrain_map = self.ensure_terrain_loaded(&terrain_needed).await;
            let generator = Arc::clone(&self.generator);
            tokio::task::spawn_blocking(move || {
                generator.generate_chunk_with_terrain(pos, &|p| {
                    terrain_map
                        .get(&p)
                        .cloned()
                        .unwrap_or_else(|| Arc::new(generator.generate_terrain(p)))
                })
            })
            .await
            .map_err(|e| {
                WorldError::Io(std::io::Error::other(format!(
                    "chunk generator panicked: {e}"
                )))
            })
        } else {
            let generator = Arc::clone(&self.generator);
            tokio::task::spawn_blocking(move || generator.generate_chunk(pos))
                .await
                .map_err(|e| {
                    WorldError::Io(std::io::Error::other(format!(
                        "chunk generator panicked: {e}"
                    )))
                })
        }
    }

    /// Saves all dirty chunks asynchronously to `.mca` storage and marks them clean.
    /// Returns the number of chunks saved.
    pub async fn save_dirty_chunks(&self) -> Result<usize> {
        let Some(io) = &self.io else {
            return Ok(0);
        };

        let handles: Vec<ChunkHandle> = self
            .chunks
            .read()
            .expect("chunks lock poisoned")
            .values()
            .cloned()
            .collect();
        let mut saved = 0usize;

        for handle in handles {
            let snapshot = {
                let mut guard = handle.write().expect("chunk lock poisoned");
                if !guard.is_dirty() {
                    continue;
                }
                guard.mark_clean();
                guard.clone()
            };
            io.save(snapshot).await?;
            saved += 1;
        }

        Ok(saved)
    }

    pub async fn loaded_chunk_count(&self) -> usize {
        self.loaded_chunk_count_sync()
    }

    /// Positions of every chunk currently held in the in-memory cache.
    pub async fn loaded_positions(&self) -> Vec<ChunkPos> {
        self.loaded_positions_sync()
    }

    /// Stores entity NBT with the chunk at `pos`, loading it first when necessary.
    pub async fn store_entities(&self, pos: ChunkPos, entities: Vec<NbtCompound>) -> Result<()> {
        let handle = self.get_or_load_chunk(pos).await?;
        handle
            .write()
            .expect("chunk lock poisoned")
            .set_saved_entities(entities);
        Ok(())
    }

    /// Synchronously removes and returns saved entity NBT for an already-loaded chunk (zero async overhead).
    pub fn take_entities_if_loaded_sync(&self, pos: ChunkPos) -> Vec<NbtCompound> {
        let Some(handle) = self.get_loaded_sync(pos) else {
            return Vec::new();
        };
        if handle
            .read()
            .expect("chunk lock poisoned")
            .saved_entities()
            .is_empty()
        {
            return Vec::new();
        }
        handle
            .write()
            .expect("chunk lock poisoned")
            .take_saved_entities()
    }

    /// Removes and returns the entity NBT stored with the chunk at `pos` (empty when none).
    pub async fn take_entities(&self, pos: ChunkPos) -> Vec<NbtCompound> {
        let Ok(handle) = self.get_or_load_chunk(pos).await else {
            return Vec::new();
        };
        if handle
            .read()
            .expect("chunk lock poisoned")
            .saved_entities()
            .is_empty()
        {
            return Vec::new();
        }
        handle
            .write()
            .expect("chunk lock poisoned")
            .take_saved_entities()
    }

    /// Drops `pos` from the in-memory cache, flushing it to `.mca` storage first when dirty.
    /// Returns `false` when the chunk is not loaded or a load for it is still in flight.
    pub async fn unload_chunk(&self, pos: ChunkPos) -> Result<bool> {
        if self
            .in_flight
            .lock()
            .expect("in_flight lock poisoned")
            .contains_key(&pos)
        {
            return Ok(false);
        }
        let Some(handle) = self
            .chunks
            .write()
            .expect("chunks lock poisoned")
            .remove(&pos)
        else {
            return Ok(false);
        };
        let snapshot = {
            let mut chunk = handle.write().expect("chunk lock poisoned");
            if chunk.is_dirty() {
                chunk.mark_clean();
                Some(chunk.clone())
            } else {
                None
            }
        };
        if let (Some(io), Some(chunk)) = (&self.io, snapshot) {
            io.save(chunk).await?;
        }
        Ok(true)
    }

    /// Initializes light on every already-loaded chunk in `loaded`, applies pending
    /// incremental edits for `center`, and reconciles `center`'s seams with its neighbours.
    fn prepare_loaded_light(loaded: &[(ChunkPos, ChunkHandle)], center: ChunkPos) {
        let mut guards: Vec<std::sync::RwLockWriteGuard<'_, Chunk>> = loaded
            .iter()
            .map(|(_, h)| h.write().expect("chunk lock poisoned"))
            .collect();
        let changed: Vec<ChunkPos> = {
            let mut world = LightWorld::new(guards.iter_mut().map(|g| &mut **g));
            for &(pos, _) in loaded {
                world.ensure_chunk_initialized(pos);
            }
            for &(pos, _) in loaded {
                world.apply_pending_changes(pos);
            }
            // A pair may have been initialized in disjoint jobs without ever
            // sharing a light world. Each seam in this 3x3 touches exactly one
            // cardinal neighbour, including the seams to diagonal sources.
            for &(pos, _) in loaded {
                if pos.x.abs_diff(center.x) + pos.z.abs_diff(center.z) == 1 {
                    world.check_chunk_edges(pos);
                }
            }
            world.changed_chunks().iter().copied().collect()
        };
        for ((pos, _), guard) in loaded.iter().zip(guards.iter_mut()) {
            if changed.contains(pos) && guard.get_cached_packet().is_some() {
                guard.invalidate_cached_packet();
            }
        }
    }

    /// Encodes `center` from already-initialized in-place light layers without copying blocks.
    fn encode_loaded_center(
        loaded: &[(ChunkPos, ChunkHandle)],
        center: ChunkPos,
        anti_xray: Option<&AntiXrayEngine>,
    ) -> Option<Bytes> {
        let center_idx = loaded.iter().position(|(p, _)| *p == center)?;
        // Without obfuscation the encoder only reads the center's reconciled light.
        let Some(engine) = anti_xray else {
            let chunk = loaded[center_idx].1.read().expect("chunk lock poisoned");
            return chunk
                .is_light_initialized()
                .then(|| chunk.initialized_packet(None).freeze());
        };
        let guards: Vec<std::sync::RwLockReadGuard<'_, Chunk>> = loaded
            .iter()
            .map(|(_, h)| h.read().expect("chunk lock poisoned"))
            .collect();
        let view = ChunkBlockView::new(guards.iter().map(|g| &**g));
        let chunk = &*guards[center_idx];
        chunk
            .is_light_initialized()
            .then(|| chunk.initialized_packet(Some((engine, &view))).freeze())
    }

    /// Loads `pos` if needed and returns its cached MC 26.3 chunk packet bytes (`Bytes`).
    /// Uses a shared read-lock fast path so concurrent players never contend on cached chunks.
    ///
    /// On a cache miss, single-chunk lighting, boundary seam checks, Anti-Xray obfuscation,
    /// and packet serialization run on a blocking worker thread (`spawn_blocking`) so Tokio
    /// async workers and the 20 TPS tick loop are never stalled.
    pub async fn encode_chunk_cached(&self, pos: ChunkPos) -> Result<Bytes> {
        let handle = self.get_or_load_chunk(pos).await?;
        if let Some(cached) = handle
            .read()
            .expect("chunk lock poisoned")
            .get_cached_packet()
        {
            return Ok(cached);
        }

        let loaded = self.loaded_around_sync(pos, 1);
        let anti_xray = self.anti_xray.clone();
        let encoded = tokio::task::spawn_blocking(move || {
            Self::prepare_loaded_light(&loaded, pos);
            Self::encode_loaded_center(&loaded, pos, anti_xray.as_deref())
        })
        .await
        .map_err(|e| {
            WorldError::Io(std::io::Error::other(format!("chunk encode panicked: {e}")))
        })?;

        let Some(encoded) = encoded else {
            return Err(WorldError::Io(std::io::Error::other(
                "chunk light was not initialized during encode",
            )));
        };
        let mut chunk = handle.write().expect("chunk lock poisoned");
        if let Some(cached) = chunk.get_cached_packet() {
            return Ok(cached);
        }
        chunk.set_cached_packet(encoded.clone());
        Ok(encoded)
    }

    /// Batch-encodes multiple already-loaded chunks in parallel on Rayon and caches their packets.
    /// Returns `(ChunkPos, Bytes)` in the exact input order for chunks that are loaded.
    pub async fn encode_chunks_batch_parallel(
        &self,
        positions: &[ChunkPos],
    ) -> Vec<(ChunkPos, Bytes)> {
        let mut results: Vec<Option<(ChunkPos, Bytes)>> = vec![None; positions.len()];
        let mut to_encode: Vec<ChunkEncodeItem> = Vec::new();

        for (idx, &pos) in positions.iter().enumerate() {
            let Some(handle) = self.get_loaded_sync(pos) else {
                continue;
            };
            if let Some(cached) = handle
                .read()
                .expect("chunk lock poisoned")
                .get_cached_packet()
            {
                results[idx] = Some((pos, cached));
            } else {
                let loaded = self.loaded_around_sync(pos, 1);
                to_encode.push((idx, pos, handle, loaded));
            }
        }

        if !to_encode.is_empty() {
            let anti_xray = self.anti_xray.clone();
            let encoded_batch = tokio::task::spawn_blocking(move || {
                use rayon::prelude::*;
                to_encode
                    .into_par_iter()
                    .map(|(idx, pos, handle, loaded)| {
                        Self::prepare_loaded_light(&loaded, pos);
                        let Some(encoded) =
                            Self::encode_loaded_center(&loaded, pos, anti_xray.as_deref())
                        else {
                            return (idx, pos, None);
                        };
                        let mut chunk = handle.write().expect("chunk lock poisoned");
                        if let Some(cached) = chunk.get_cached_packet() {
                            return (idx, pos, Some(cached));
                        }
                        chunk.set_cached_packet(encoded.clone());
                        (idx, pos, Some(encoded))
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();

            for (idx, pos, maybe_bytes) in encoded_batch {
                if let Some(bytes) = maybe_bytes {
                    results[idx] = Some((pos, bytes));
                }
            }
        }

        results.into_iter().flatten().collect()
    }

    /// Applies queued block changes incrementally around `center` and returns
    /// `ClientboundLightUpdatePacket` bodies for loaded chunks whose light changed.
    pub fn relight_around_sync(&self, center: ChunkPos) -> Vec<(ChunkPos, Vec<u8>)> {
        let loaded = self.loaded_around_sync(center, 1);
        if loaded.is_empty() {
            return Vec::new();
        }
        let mut guards: Vec<std::sync::RwLockWriteGuard<'_, Chunk>> = loaded
            .iter()
            .map(|(_, h)| h.write().expect("chunk lock poisoned"))
            .collect();

        let was_initialized: HashSet<ChunkPos> = loaded
            .iter()
            .zip(guards.iter())
            .filter(|(_, chunk)| chunk.is_light_initialized())
            .map(|((pos, _), _)| *pos)
            .collect();

        let changed: HashSet<ChunkPos> = {
            let mut world = LightWorld::new(guards.iter_mut().map(|g| &mut **g));
            let newly_initialized: Vec<ChunkPos> = loaded
                .iter()
                .map(|&(pos, _)| pos)
                .filter(|&pos| world.ensure_chunk_initialized(pos))
                .collect();
            for &(pos, _) in &loaded {
                world.apply_pending_changes(pos);
            }
            for pos in newly_initialized {
                world.check_chunk_edges(pos);
            }
            world.changed_chunks().clone()
        };

        let mut updates = Vec::new();
        for ((pos, _), chunk) in loaded.iter().zip(guards.iter_mut()) {
            if !was_initialized.contains(pos) {
                chunk.invalidate_cached_packet();
                continue;
            }
            if changed.contains(pos) {
                let chunk_pos = *pos;
                chunk.invalidate_cached_packet();
                let block_layers = chunk.block_light().unwrap_or(&[]);
                let light =
                    ChunkLightData::compute_with_sky(chunk, block_layers, chunk.sky_light());
                let body = light.encode_light_update_packet(chunk_pos);
                updates.push((chunk_pos, body));
            }
        }
        updates
    }

    /// Async wrapper around `relight_around_sync`.
    pub async fn relight_around(&self, center: ChunkPos) -> Vec<(ChunkPos, Vec<u8>)> {
        self.relight_around_sync(center)
    }

    pub fn shutdown(&self) {
        if let Some(io) = &self.io {
            io.shutdown();
        }
    }
}

/// Computes `(chunks_to_load, chunks_to_unload)` when a player's chunk center moves from
/// `old_center` to `new_center` with Chebyshev `radius`.
/// `chunks_to_load` is sorted nearest-first from `new_center`.
pub fn chunk_view_diff(
    old_center: Option<ChunkPos>,
    new_center: ChunkPos,
    radius: i32,
) -> (Vec<ChunkPos>, Vec<ChunkPos>) {
    let radius = radius.max(0);
    let mut to_load = Vec::new();
    let mut to_unload = Vec::new();

    for cx in (new_center.x - radius)..=(new_center.x + radius) {
        for cz in (new_center.z - radius)..=(new_center.z + radius) {
            let pos = ChunkPos::new(cx, cz);
            let was_loaded = old_center.is_some_and(|old| in_view(old, pos, radius));
            if !was_loaded {
                to_load.push(pos);
            }
        }
    }

    if let Some(old) = old_center {
        for cx in (old.x - radius)..=(old.x + radius) {
            for cz in (old.z - radius)..=(old.z + radius) {
                let pos = ChunkPos::new(cx, cz);
                if !in_view(new_center, pos, radius) {
                    to_unload.push(pos);
                }
            }
        }
    }

    to_load.sort_by_key(|p| {
        let dx = i64::from(p.x - new_center.x);
        let dz = i64::from(p.z - new_center.z);
        dx * dx + dz * dz
    });

    (to_load, to_unload)
}

#[inline]
const fn in_view(center: ChunkPos, pos: ChunkPos, radius: i32) -> bool {
    (pos.x - center.x).abs() <= radius && (pos.z - center.z).abs() <= radius
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::world::generator::SuperflatGenerator;

    struct CountingGenerator {
        calls: AtomicUsize,
    }

    impl ChunkGenerator for CountingGenerator {
        fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
            self.calls.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(15));
            SuperflatGenerator::default().generate_chunk(pos)
        }
    }

    #[tokio::test]
    async fn deduplicates_concurrent_chunk_loads() {
        let generator = Arc::new(CountingGenerator {
            calls: AtomicUsize::new(0),
        });
        let mgr = Arc::new(ChunkManager::in_memory(generator.clone()));
        let pos = ChunkPos::new(3, -4);

        let mut tasks = Vec::new();
        for _ in 0..8 {
            let m = Arc::clone(&mgr);
            tasks.push(tokio::spawn(async move {
                m.get_or_load_chunk(pos).await.unwrap()
            }));
        }

        let mut handles = Vec::new();
        for t in tasks {
            handles.push(t.await.unwrap());
        }

        // All 8 concurrent callers share the exact same Arc and triggered generation only once
        assert_eq!(generator.calls.load(Ordering::SeqCst), 1);
        for h in &handles[1..] {
            assert!(Arc::ptr_eq(&handles[0], h));
        }
    }

    #[tokio::test]
    async fn ensure_tickets_loaded_waits_for_in_flight_claims() {
        let generator = Arc::new(CountingGenerator {
            calls: AtomicUsize::new(0),
        });
        let mgr = Arc::new(ChunkManager::in_memory(generator.clone()));
        let pos = ChunkPos::new(2, 5);

        let first = {
            let m = Arc::clone(&mgr);
            tokio::spawn(async move { m.ensure_tickets_loaded(&[pos]).await })
        };
        for _ in 0..200 {
            if mgr.is_in_flight_sync(pos) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert!(mgr.is_in_flight_sync(pos));
        assert!(!mgr.is_loaded_sync(pos));

        // A concurrent caller must wait for the in-flight owner instead of returning early.
        let newly_loaded = mgr.ensure_tickets_loaded(&[pos]).await;
        assert!(mgr.is_loaded_sync(pos));
        assert_eq!(newly_loaded, 0);
        assert_eq!(first.await.unwrap(), 1);
        assert_eq!(generator.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn saves_dirty_chunks_to_disk_and_reloads_on_restart() {
        let unique = format!(
            "zcraft_mgr_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        );
        let dir = std::env::temp_dir().join(unique);
        let pos = ChunkPos::new(1, -2);

        {
            let mgr =
                ChunkManager::with_region_dir(dir.clone(), Arc::new(SuperflatGenerator::default()))
                    .unwrap();
            let handle = mgr.get_or_load_chunk(pos).await.unwrap();
            handle.write().unwrap().set_block(4, 20, 7, 14); // cobblestone
            assert_eq!(mgr.save_dirty_chunks().await.unwrap(), 1);
            assert_eq!(mgr.save_dirty_chunks().await.unwrap(), 0);
            mgr.shutdown();
        }

        {
            let mgr =
                ChunkManager::with_region_dir(dir.clone(), Arc::new(SuperflatGenerator::default()))
                    .unwrap();
            let handle = mgr.get_or_load_chunk(pos).await.unwrap();
            assert_eq!(handle.read().unwrap().get_block(4, 20, 7), 14);
            mgr.shutdown();
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chunk_view_diff_computes_exact_enter_and_leave_sets() {
        let (load0, unload0) = chunk_view_diff(None, ChunkPos::new(0, 0), 1);
        assert_eq!(load0.len(), 9);
        assert!(unload0.is_empty());
        assert_eq!(load0[0], ChunkPos::new(0, 0)); // nearest first

        // Move +1 on X axis: 3 new chunks enter at x=2, 3 old chunks leave at x=-1
        let (load1, unload1) = chunk_view_diff(Some(ChunkPos::new(0, 0)), ChunkPos::new(1, 0), 1);
        assert_eq!(load1.len(), 3);
        assert_eq!(unload1.len(), 3);
        assert!(load1.iter().all(|p| p.x == 2));
        assert!(unload1.iter().all(|p| p.x == -1));
    }

    fn state(name: &str) -> u32 {
        crate::core::GameRegistries::global()
            .block_state_id(name)
            .unwrap_or_else(|| panic!("missing block {name}"))
    }

    /// Decodes a `ClientboundLevelChunkWithLightPacket` body and returns the block state at
    /// chunk-local `(x, y, z)` (world `y`).
    fn block_state_in_packet(body: &[u8], x: usize, y: i32, z: usize) -> u32 {
        let mut r = crate::protocol::PacketReader::new(body);
        r.read_i32().unwrap();
        r.read_i32().unwrap();
        let heightmaps = r.read_varint().unwrap();
        for _ in 0..heightmaps {
            r.read_varint().unwrap();
            let words = r.read_varint().unwrap();
            for _ in 0..words {
                r.read_i64().unwrap();
            }
        }
        let sections = r.read_byte_array(1 << 24).unwrap();
        let mut sr = crate::protocol::PacketReader::new(&sections);
        let sec_idx = ((y - crate::world::OVERWORLD_MIN_Y) / 16) as usize;
        let local_y = ((y - crate::world::OVERWORLD_MIN_Y) % 16) as usize;
        let mut section = None;
        for idx in 0..=sec_idx {
            let decoded = super::super::chunk::ChunkSection::read_network(&mut sr).unwrap();
            if idx == sec_idx {
                section = Some(decoded);
            }
        }
        section.unwrap().get_block(x, local_y, z)
    }

    #[tokio::test]
    async fn batch_packet_matches_standalone_and_reuses_cached_bytes() {
        let mgr = ChunkManager::in_memory(Arc::new(SuperflatGenerator::default()));
        let pos = ChunkPos::new(-2, 1);
        let handle = mgr.get_or_load_chunk(pos).await.unwrap();
        let expected = {
            let mut chunk = handle.write().unwrap();
            chunk.set_block(4, -48, 8, state("minecraft:torch"));
            chunk.encode_chunk_with_light_packet()
        };
        let batch = mgr
            .encode_chunks_batch_parallel(&[pos, ChunkPos::ZERO, pos])
            .await;
        assert_eq!(batch.len(), 2);
        let cached = mgr.encode_chunk_cached(pos).await.unwrap();
        for (actual_pos, bytes) in batch {
            assert_eq!(actual_pos, pos);
            assert_eq!(bytes.as_ref(), expected.as_slice());
            assert_eq!(bytes.as_ptr(), cached.as_ptr());
        }
    }

    #[tokio::test]
    async fn independently_lit_neighbours_reconcile_diagonal_source_before_encoding() {
        let mgr = ChunkManager::in_memory(Arc::new(SuperflatGenerator::default()));
        let center = mgr.get_or_load_chunk(ChunkPos::ZERO).await.unwrap();
        let east = mgr.get_or_load_chunk(ChunkPos::new(1, 0)).await.unwrap();
        let diagonal = mgr.get_or_load_chunk(ChunkPos::new(1, 1)).await.unwrap();
        diagonal
            .write()
            .unwrap()
            .set_block(0, -48, 0, state("minecraft:torch"));
        for chunk in [&center, &east, &diagonal] {
            chunk.write().unwrap().initialize_light();
        }
        let bytes = mgr.encode_chunk_cached(ChunkPos::ZERO).await.unwrap();
        let guard = center.read().unwrap();
        assert_eq!(guard.block_light_at(15, -48, 15), 12);
        assert_eq!(bytes.as_ref(), guard.encode_chunk_with_light_packet());
    }

    #[tokio::test]
    async fn cached_chunk_packet_carries_neighbour_block_light() {
        let mgr = ChunkManager::in_memory(Arc::new(SuperflatGenerator::default()));
        let east = mgr.get_or_load_chunk(ChunkPos::new(1, 0)).await.unwrap();
        east.write()
            .unwrap()
            .set_block(1, -48, 8, state("minecraft:torch"));

        mgr.encode_chunk_cached(ChunkPos::ZERO).await.unwrap();
        let center = mgr.get_or_load_chunk(ChunkPos::ZERO).await.unwrap();
        let guard = center.read().unwrap();
        let layers = guard.block_light().expect("block light must be stored");
        // Torch at world x=17; centre chunk x=15 is two blocks away -> 14 - 2
        assert_eq!(layers[1].get(15, 0, 8), 12);
    }

    #[tokio::test]
    async fn relight_around_reports_only_changed_chunks() {
        let mgr = ChunkManager::in_memory(Arc::new(SuperflatGenerator::default()));
        let pos = ChunkPos::new(2, -1);
        // Encode once so the chunk has a known "client" light baseline
        mgr.encode_chunk_cached(pos).await.unwrap();
        let handle = mgr.get_or_load_chunk(pos).await.unwrap();
        handle
            .write()
            .unwrap()
            .set_block(8, -48, 8, state("minecraft:torch"));

        let updates = mgr.relight_around(pos).await;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].0, ChunkPos::new(2, -1));

        // Nothing changed -> no packets, and stored light is kept
        assert!(mgr.relight_around(pos).await.is_empty());

        handle.write().unwrap().set_block(8, -48, 8, 0);
        let updates = mgr.relight_around(pos).await;
        assert_eq!(updates.len(), 1);
    }

    #[tokio::test]
    async fn relight_around_updates_skylight_on_roof_open_and_close() {
        let mgr = ChunkManager::in_memory(Arc::new(SuperflatGenerator::default()));
        let pos = ChunkPos::ZERO;
        let stone = state("minecraft:stone");
        let handle = mgr.get_or_load_chunk(pos).await.unwrap();
        // Build a sealed 7x4x7 stone room above the superflat floor (floor at y=-49, interior y=-48..-46, roof y=-45)
        {
            let mut chunk = handle.write().unwrap();
            for y in -48..=-45 {
                for z in 5..=11 {
                    for x in 5..=11 {
                        let is_wall = x == 5 || x == 11 || z == 5 || z == 11 || y == -45;
                        if is_wall {
                            chunk.set_block(x, y, z, stone);
                        }
                    }
                }
            }
        }
        // Encode baseline so client knows the sealed room is dark inside
        mgr.encode_chunk_cached(pos).await.unwrap();
        {
            let guard = handle.read().unwrap();
            let sky = guard.sky_light().expect("sky light stored");
            // Section 1 covers y = -48..-33 -> local_y = 0 is y = -48
            assert_eq!(sky[1].get(8, 0, 8), 0);
        }

        // Open a 1-block skylight at (8, -45, 8)
        handle.write().unwrap().set_block(8, -45, 8, 0);
        let updates = mgr.relight_around(pos).await;
        assert_eq!(updates.len(), 1);
        {
            let guard = handle.read().unwrap();
            let sky = guard.sky_light().expect("sky light updated");
            assert_eq!(sky[1].get(8, 0, 8), 15);
            assert!(sky[1].get(7, 0, 8) >= 13);
        }

        // Seal the skylight back
        handle.write().unwrap().set_block(8, -45, 8, stone);
        let updates = mgr.relight_around(pos).await;
        assert_eq!(updates.len(), 1);
        {
            let guard = handle.read().unwrap();
            let sky = guard.sky_light().expect("sky light re-darkened");
            assert_eq!(sky[1].get(8, 0, 8), 0);
        }
    }

    #[tokio::test]
    async fn relight_around_updates_neighbour_chunk_block_light_across_border() {
        let mgr = ChunkManager::in_memory(Arc::new(SuperflatGenerator::default()));
        let center_pos = ChunkPos::ZERO;
        let east_pos = ChunkPos::new(1, 0);
        // Initialize both chunks and reconcile their shared seam.
        mgr.encode_chunk_cached(center_pos).await.unwrap();
        mgr.encode_chunk_cached(east_pos).await.unwrap();

        let east = mgr.get_or_load_chunk(east_pos).await.unwrap();
        east.write()
            .unwrap()
            .set_block(1, -48, 8, state("minecraft:torch"));
        let updates = mgr.relight_around(east_pos).await;
        let changed: Vec<ChunkPos> = updates.iter().map(|(pos, _)| *pos).collect();
        assert!(changed.contains(&east_pos));
        assert!(changed.contains(&center_pos));

        let center = mgr.get_or_load_chunk(center_pos).await.unwrap();
        assert_eq!(center.read().unwrap().block_light_at(15, -48, 8), 12);
        assert_eq!(east.read().unwrap().block_light_at(1, -48, 8), 14);

        east.write().unwrap().set_block(1, -48, 8, 0);
        let updates = mgr.relight_around(east_pos).await;
        let changed: Vec<ChunkPos> = updates.iter().map(|(pos, _)| *pos).collect();
        assert!(changed.contains(&east_pos));
        assert!(changed.contains(&center_pos));
        assert_eq!(center.read().unwrap().block_light_at(15, -48, 8), 0);
        assert_eq!(east.read().unwrap().block_light_at(1, -48, 8), 0);
    }

    #[tokio::test]
    async fn anti_xray_obfuscates_buried_ore_in_cached_chunk_packet() {
        let ore = state("minecraft:diamond_ore");
        let stone = state("minecraft:stone");

        let build = |anti_xray: bool| async move {
            let mut mgr = ChunkManager::in_memory(Arc::new(SuperflatGenerator::default()));
            if anti_xray {
                mgr = mgr.with_anti_xray(super::super::anti_xray::AntiXrayEngine::new(
                    &super::super::anti_xray::AntiXrayConfig {
                        enabled: true,
                        ..Default::default()
                    },
                    "minecraft:overworld",
                ));
            }
            let handle = mgr.get_or_load_chunk(ChunkPos::ZERO).await.unwrap();
            {
                let mut chunk = handle.write().unwrap();
                for y in -49..=-47 {
                    for z in 7..10 {
                        for x in 7..10 {
                            chunk.set_block(x, y, z, stone);
                        }
                    }
                }
                chunk.set_block(8, -48, 8, ore);
            }
            let body = mgr.encode_chunk_cached(ChunkPos::ZERO).await.unwrap();
            block_state_in_packet(&body, 8, -48, 8)
        };

        assert_eq!(build(false).await, ore);
        assert_eq!(build(true).await, state("minecraft:deepslate"));
    }

    #[tokio::test]
    async fn staged_prototype_pipeline_is_deterministic_and_preserves_cross_chunk_boundaries() {
        let data_dir = std::path::Path::new("assets/vanilla/26.3/data");
        if !data_dir.is_dir() {
            return;
        }
        let overworld_pack = super::super::OverworldDataPack::load_from_datapack(data_dir);
        let structures = Arc::new(super::super::StructureRegistry::load_from_vanilla_datapack(
            data_dir,
        ));
        let worldgen = Arc::new(
            super::super::NoiseChunkGenerator::from_datapack(42, overworld_pack, structures)
                .with_vanilla_density_pipeline(data_dir),
        );
        assert!(worldgen.supports_staged_decoration());

        let origin = worldgen.spawn_origin_chunk();
        let mut grid_3x3 = Vec::with_capacity(9);
        for dz in -1..=1 {
            for dx in -1..=1 {
                grid_3x3.push(ChunkPos::new(origin.x + dx, origin.z + dz));
            }
        }

        // Batch load entire 3x3 region at once
        let mgr_batch = ChunkManager::in_memory(Arc::clone(&worldgen) as Arc<dyn ChunkGenerator>);
        assert_eq!(mgr_batch.ensure_tickets_loaded(&grid_3x3).await, 9);

        // Incremental load: load left 2 columns first, then right column (crosses active seam!)
        let mgr_inc = ChunkManager::in_memory(Arc::clone(&worldgen) as Arc<dyn ChunkGenerator>);
        let left: Vec<ChunkPos> = grid_3x3
            .iter()
            .copied()
            .filter(|p| p.x <= origin.x)
            .collect();
        let right: Vec<ChunkPos> = grid_3x3
            .iter()
            .copied()
            .filter(|p| p.x > origin.x)
            .collect();
        assert_eq!(mgr_inc.ensure_tickets_loaded(&left).await, 6);
        assert_eq!(mgr_inc.ensure_tickets_loaded(&right).await, 3);

        // Second fresh batch run must be 100% bit-for-bit identical (deterministic checkerboard)
        let mgr_batch2 = ChunkManager::in_memory(Arc::clone(&worldgen) as Arc<dyn ChunkGenerator>);
        assert_eq!(mgr_batch2.ensure_tickets_loaded(&grid_3x3).await, 9);

        let mut total_blocks = 0usize;
        let mut seam_inc_diffs = 0usize;
        let mut standalone_diffs = 0usize;
        for &pos in &grid_3x3 {
            let h1 = mgr_batch.get_loaded_sync(pos).unwrap();
            let h2 = mgr_batch2.get_loaded_sync(pos).unwrap();
            let hi = mgr_inc.get_loaded_sync(pos).unwrap();
            let c1 = h1.read().unwrap();
            let c2 = h2.read().unwrap();
            let ci = hi.read().unwrap();
            for y in -64..320 {
                for lz in 0..16 {
                    for lx in 0..16 {
                        total_blocks += 1;
                        let b1 = c1.get_block(lx, y, lz);
                        let b2 = c2.get_block(lx, y, lz);
                        let bi = ci.get_block(lx, y, lz);
                        assert_eq!(
                            b1,
                            b2,
                            "staged pipeline must be deterministic at ({}, {}, {})",
                            pos.x * 16 + lx as i32,
                            y,
                            pos.z * 16 + lz as i32
                        );
                        if b1 != bi {
                            seam_inc_diffs += 1;
                        }
                    }
                }
            }
        }
        // Also compare center chunk against standalone 5x5 `generate_chunk`.
        // Different neighbor decoration order (checkerboard vs (-1,-1)..(+1,+1)) can only affect
        // overlapping cross-chunk features (e.g. adjacent dark oaks or lush cave clay/moss), < 1%.
        let standalone_center = worldgen.generate_chunk(origin);
        let h_center = mgr_batch.get_loaded_sync(origin).unwrap();
        let c_center = h_center.read().unwrap();
        for y in -64..320 {
            for lz in 0..16 {
                for lx in 0..16 {
                    if c_center.get_block(lx, y, lz) != standalone_center.get_block(lx, y, lz) {
                        standalone_diffs += 1;
                    }
                }
            }
        }
        assert!(
            seam_inc_diffs * 100 < total_blocks,
            "excessive incremental seam diff: {seam_inc_diffs}/{total_blocks}"
        );
        assert!(
            standalone_diffs * 100 < 98_304,
            "excessive standalone diff at origin: {standalone_diffs}/98304"
        );
    }

    #[tokio::test]
    async fn disk_loaded_chunks_commit_before_newly_generated_siblings() {
        use std::sync::Barrier;

        let dir =
            std::env::temp_dir().join(format!("zcraft_w5_disk_fast_commit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let saved_pos = ChunkPos::new(0, 0);
        let gen_pos = ChunkPos::new(1, 0);

        // 1. Persist `saved_pos` to disk using a clean manager.
        {
            let prep =
                ChunkManager::with_region_dir(dir.clone(), Arc::new(SuperflatGenerator::default()))
                    .unwrap();
            let h = prep.get_or_load_chunk(saved_pos).await.unwrap();
            h.write()
                .unwrap()
                .set_block(0, -48, 0, state("minecraft:stone"));
            assert_eq!(prep.save_dirty_chunks().await.unwrap(), 1);
        }

        // 2. Reopen with a blocking generator that stalls `gen_pos` on a barrier.
        struct BlockingGen {
            entered: Arc<Barrier>,
            release: Arc<Barrier>,
        }
        impl ChunkGenerator for BlockingGen {
            fn generate_chunk(&self, pos: ChunkPos) -> Chunk {
                self.entered.wait();
                self.release.wait();
                SuperflatGenerator::default().generate_chunk(pos)
            }
        }
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let mgr = Arc::new(
            ChunkManager::with_region_dir(
                dir.clone(),
                Arc::new(BlockingGen {
                    entered: Arc::clone(&entered),
                    release: Arc::clone(&release),
                }),
            )
            .unwrap(),
        );

        let mgr_task = Arc::clone(&mgr);
        let task =
            tokio::spawn(
                async move { mgr_task.ensure_tickets_loaded(&[saved_pos, gen_pos]).await },
            );

        // Wait until `gen_pos` has entered generation; `saved_pos` MUST already be committed.
        tokio::task::spawn_blocking(move || entered.wait())
            .await
            .unwrap();
        assert!(
            mgr.is_loaded_sync(saved_pos),
            "disk-loaded chunk must commit before sibling generation completes"
        );
        assert!(
            !mgr.is_loaded_sync(gen_pos),
            "blocking sibling should not be loaded yet"
        );

        tokio::task::spawn_blocking(move || release.wait())
            .await
            .unwrap();
        assert_eq!(task.await.unwrap(), 2);
        assert!(mgr.is_loaded_sync(gen_pos));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn streaming_microbatches_cancel_stale_positions() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let mgr = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let keep_outer = Arc::new(AtomicBool::new(false));
        let keep_flag = Arc::clone(&keep_outer);
        let near = ChunkPos::new(0, 0);
        let far = ChunkPos::new(10, 0);
        mgr.schedule_chunks_streaming(vec![near, far], 1, move |pos| {
            pos == near || keep_flag.load(Ordering::Acquire)
        });

        for _ in 0..50 {
            if mgr.is_loaded_sync(near) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(mgr.is_loaded_sync(near));
        assert!(
            !mgr.is_loaded_sync(far),
            "stale out-of-range chunk must be skipped before generation"
        );
    }

    #[tokio::test]
    #[ignore = "stress test; run with cargo test --release --lib relight_around_stress -- --ignored --nocapture"]
    async fn relight_around_stress() {
        use std::time::{Duration, Instant};

        let mgr = ChunkManager::in_memory(Arc::new(SuperflatGenerator::default()));
        for dz in -1..=1 {
            for dx in -1..=1 {
                mgr.get_or_load_chunk(ChunkPos::new(dx, dz)).await.unwrap();
            }
        }
        mgr.encode_chunk_cached(ChunkPos::ZERO).await.unwrap();
        let handle = mgr.get_or_load_chunk(ChunkPos::ZERO).await.unwrap();
        let choices = [
            0,
            state("minecraft:stone"),
            state("minecraft:glass"),
            state("minecraft:water"),
            state("minecraft:torch"),
            state("minecraft:glowstone"),
        ];
        let steps = 1000u32;
        let mut seed = 0x0bad_f00du32;
        let mut durations: Vec<Duration> = Vec::with_capacity(steps as usize);
        let mut total_updates = 0usize;
        let mut total_edits = 0usize;
        for _ in 0..steps {
            let batch = 1 + (seed % 4) as usize;
            let mut edits = 0usize;
            {
                let mut chunk = handle.write().unwrap();
                for _ in 0..batch {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let x = (seed >> 8) as usize % 16;
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let z = (seed >> 8) as usize % 16;
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let y = -50 + ((seed >> 8) % 14) as i32;
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let state_id = choices[((seed >> 8) as usize) % choices.len()];
                    if chunk.set_block(x, y, z, state_id).is_some() {
                        edits += 1;
                    }
                }
            }
            total_edits += edits;
            let start = Instant::now();
            let updates = mgr.relight_around_sync(ChunkPos::ZERO);
            durations.push(start.elapsed());
            total_updates += updates.len();
        }
        durations.sort_unstable();
        let total: Duration = durations.iter().sum();
        let n = durations.len();
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        println!(
            "[stress-manager] steps={} edits={} updates={} avg={:.3}ms p50={:.3}ms p95={:.3}ms p99={:.3}ms total={:.3}ms relight/s={:.0}",
            steps,
            total_edits,
            total_updates,
            ms(total) / steps as f64,
            ms(durations[n / 2]),
            ms(durations[n * 95 / 100]),
            ms(durations[n * 99 / 100]),
            ms(total),
            steps as f64 / total.as_secs_f64()
        );
    }
}
