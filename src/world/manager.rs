//! Async chunk manager with dedicated RegionFile I/O worker, concurrent load deduplication,
//! in-memory chunk cache, dirty-chunk flushing, and view-distance diff calculation.
//!
//! Inspired by Paper / Moonrise `RegionFileIOThread` and `ServerChunkCache`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use bytes::Bytes;
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::core::ChunkPos;
use crate::nbt::NbtCompound;

use super::anti_xray::AntiXrayEngine;
use super::anvil::RegionStorage;
use super::chunk::{Chunk, OVERWORLD_SECTIONS};
use super::error::{Result, WorldError};
use super::generator::ChunkGenerator;
use super::light::{BlockRegion, ChunkLightData};

/// Shared handle to a loaded chunk protected by a low-overhead synchronous `std::sync::RwLock`.
///
/// Chunk reads and writes are purely in-memory nanosecond operations and never cross `.await`
/// points, allowing synchronous per-tick caches (`TickChunkCache`) and Rayon region workers to
/// access block state data without Tokio async lock overhead.
pub type ChunkHandle = Arc<RwLock<Chunk>>;

enum IoCommand {
    Load {
        pos: ChunkPos,
        reply: oneshot::Sender<Result<Option<Chunk>>>,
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

/// Async chunk manager handling caching, deduplicated loading/generation, and disk persistence.
pub struct ChunkManager {
    chunks: RwLock<HashMap<ChunkPos, ChunkHandle>>,
    in_flight: Mutex<HashMap<ChunkPos, Vec<oneshot::Sender<Result<ChunkHandle>>>>>,
    generator: Arc<dyn ChunkGenerator>,
    io: Option<IoWorker>,
    anti_xray: Option<Arc<AntiXrayEngine>>,
}

impl ChunkManager {
    /// Creates an in-memory-only `ChunkManager` (no disk persistence).
    pub fn in_memory(generator: Arc<dyn ChunkGenerator>) -> Self {
        Self {
            chunks: RwLock::new(HashMap::new()),
            in_flight: Mutex::new(HashMap::new()),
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
            chunks: RwLock::new(HashMap::new()),
            in_flight: Mutex::new(HashMap::new()),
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

    /// Returns a handle to `pos` if already loaded in memory (without triggering disk/gen I/O).
    pub fn get_loaded_sync(&self, pos: ChunkPos) -> Option<ChunkHandle> {
        self.chunks
            .read()
            .expect("chunks lock poisoned")
            .get(&pos)
            .cloned()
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

    /// Generates all uncached chunks in `positions` in parallel across Rayon worker threads
    /// without blocking the Tokio runtime, inserting them into the chunk cache.
    pub async fn preload_chunks_parallel(&self, positions: &[ChunkPos]) -> usize {
        let missing: Vec<ChunkPos> = {
            let guard = self.chunks.read().expect("chunks lock poisoned");
            positions
                .iter()
                .copied()
                .filter(|p| !guard.contains_key(p))
                .collect()
        };
        if missing.is_empty() {
            return 0;
        }
        let generator = Arc::clone(&self.generator);
        let generated: Vec<(ChunkPos, Chunk)> = tokio::task::spawn_blocking(move || {
            use rayon::prelude::*;
            missing
                .into_par_iter()
                .map(|pos| (pos, generator.generate_chunk(pos)))
                .collect()
        })
        .await
        .unwrap_or_default();

        let count = generated.len();
        let mut guard = self.chunks.write().expect("chunks lock poisoned");
        for (pos, chunk) in generated {
            guard
                .entry(pos)
                .or_insert_with(|| Arc::new(RwLock::new(chunk)));
        }
        count
    }

    /// Ensures all `positions` are loaded in memory using a two-stage pipeline:
    /// 1. Checks disk storage (`IoWorker`) for uncached chunks.
    /// 2. Generates all remaining new chunks and computes their initial block/sky light
    ///    in parallel on the Rayon thread pool without blocking Tokio workers.
    ///
    /// Returns the number of newly loaded or generated chunks.
    pub async fn ensure_tickets_loaded(&self, positions: &[ChunkPos]) -> usize {
        let missing: Vec<ChunkPos> = {
            let guard = self.chunks.read().expect("chunks lock poisoned");
            positions
                .iter()
                .copied()
                .filter(|p| !guard.contains_key(p))
                .collect()
        };
        if missing.is_empty() {
            return 0;
        }

        let mut loaded_from_disk: Vec<(ChunkPos, Chunk)> = Vec::new();
        let mut to_generate: Vec<ChunkPos> = Vec::new();

        if let Some(io) = &self.io {
            for pos in missing {
                match io.load(pos).await {
                    Ok(Some(chunk)) => loaded_from_disk.push((pos, chunk)),
                    _ => to_generate.push(pos),
                }
            }
        } else {
            to_generate = missing;
        }

        let generated: Vec<(ChunkPos, Chunk)> = if to_generate.is_empty() {
            Vec::new()
        } else {
            let generator = Arc::clone(&self.generator);
            tokio::task::spawn_blocking(move || {
                use rayon::prelude::*;
                to_generate
                    .into_par_iter()
                    .map(|pos| {
                        let mut chunk = generator.generate_chunk(pos);
                        let mut region = BlockRegion::around(&chunk, 1, |_| None);
                        region.propagate_block_light();
                        let block_layers =
                            region.extract_block_light(pos, chunk.min_y(), chunk.sections().len());
                        chunk.set_block_light(block_layers);
                        if chunk.has_skylight() {
                            region.propagate_sky_light();
                            let sky_layers = region.extract_sky_light(
                                pos,
                                chunk.min_y(),
                                chunk.sections().len(),
                            );
                            chunk.set_sky_light(sky_layers);
                        }
                        (pos, chunk)
                    })
                    .collect()
            })
            .await
            .unwrap_or_default()
        };

        let total = loaded_from_disk.len() + generated.len();
        if total > 0 {
            let mut inserted_positions: std::collections::HashSet<ChunkPos> =
                std::collections::HashSet::with_capacity(total);
            let mut stale_neighbours: Vec<(ChunkPos, ChunkHandle)> = Vec::new();
            {
                let mut guard = self.chunks.write().expect("chunks lock poisoned");
                for (pos, chunk) in loaded_from_disk.into_iter().chain(generated) {
                    if let std::collections::hash_map::Entry::Vacant(e) = guard.entry(pos) {
                        e.insert(Arc::new(RwLock::new(chunk)));
                        inserted_positions.insert(pos);
                    }
                }
                let mut seen = std::collections::HashSet::new();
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
            stale_neighbours.sort_by_key(|(p, _)| (p.x, p.z));
            for (_, handle) in stale_neighbours {
                handle
                    .write()
                    .expect("chunk lock poisoned")
                    .invalidate_cached_packet();
            }
        }
        total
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
            let mut inflight = self.in_flight.lock().await;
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
                let handle = Arc::new(RwLock::new(chunk));
                self.chunks
                    .write()
                    .expect("chunks lock poisoned")
                    .insert(pos, Arc::clone(&handle));
                Ok(handle)
            }
            Err(e) => Err(e),
        };

        // 4. Notify all deduplicated waiters
        let waiters = self.in_flight.lock().await.remove(&pos).unwrap_or_default();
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

        let generator = Arc::clone(&self.generator);
        tokio::task::spawn_blocking(move || generator.generate_chunk(pos))
            .await
            .map_err(|e| {
                WorldError::Io(std::io::Error::other(format!(
                    "chunk generator panicked: {e}"
                )))
            })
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
        if self.in_flight.lock().await.contains_key(&pos) {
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

    /// Loads `pos` if needed and returns its cached MC 26.3 chunk packet bytes (`Bytes`).
    /// Uses a shared read-lock fast path so concurrent players never contend on cached chunks.
    ///
    /// On a cache miss the packet is built with block light propagated across the 3x3 chunk
    /// neighbourhood (loaded neighbours only) and, when Anti-Xray is enabled for this manager,
    /// with obfuscated block sections.
    pub async fn encode_chunk_cached(&self, pos: ChunkPos) -> Result<Bytes> {
        let handle = self.get_or_load_chunk(pos).await?;
        if let Some(cached) = handle
            .read()
            .expect("chunk lock poisoned")
            .get_cached_packet()
        {
            return Ok(cached);
        }

        let (encoded, block_layers, sky_layers) = {
            let loaded = self.loaded_around_sync(pos, 1);
            let mut guards = Vec::with_capacity(loaded.len());
            for (_, handle) in &loaded {
                guards.push(handle.read().expect("chunk lock poisoned"));
            }
            let center = loaded
                .iter()
                .position(|(p, _)| *p == pos)
                .map(|i| &*guards[i])
                .expect("center chunk must be loaded");

            let mut region = BlockRegion::around(center, 1, |p| {
                loaded
                    .iter()
                    .position(|(candidate, _)| *candidate == p)
                    .map(|i| &*guards[i])
            });
            region.propagate_block_light();
            let block_layers =
                region.extract_block_light(pos, center.min_y(), center.sections().len());
            let sky_layers = if center.has_skylight() {
                region.propagate_sky_light();
                Some(region.extract_sky_light(pos, center.min_y(), center.sections().len()))
            } else {
                None
            };
            let light =
                ChunkLightData::compute_with_sky(center, &block_layers, sky_layers.as_deref());
            let anti_xray = self.anti_xray.as_deref().map(|engine| (engine, &region));
            (
                center.encode_chunk_packet(&light, anti_xray),
                block_layers,
                sky_layers,
            )
        };

        let mut chunk = handle.write().expect("chunk lock poisoned");
        if let Some(cached) = chunk.get_cached_packet() {
            return Ok(cached);
        }
        chunk.set_block_light(block_layers);
        if let Some(sky) = sky_layers {
            chunk.set_sky_light(sky);
        }
        let encoded = Bytes::from(encoded);
        chunk.set_cached_packet(encoded.clone());
        Ok(encoded)
    }

    /// Recomputes block light and sky light around `center` after a block change and returns
    /// `ClientboundLightUpdatePacket` bodies for every loaded chunk whose light changed.
    pub fn relight_around_sync(&self, center: ChunkPos) -> Vec<(ChunkPos, Vec<u8>)> {
        let loaded = self.loaded_around_sync(center, 2);
        if loaded.is_empty() {
            return Vec::new();
        }

        // Read phase: propagate both light channels over the 5x5 neighbourhood in one pass.
        type ChunkLightEntry = (
            ChunkPos,
            Vec<super::light::DataLayer>,
            Option<Vec<super::light::DataLayer>>,
        );
        let computed: Vec<ChunkLightEntry> = {
            let mut guards = Vec::with_capacity(loaded.len());
            for (_, handle) in &loaded {
                guards.push(handle.read().expect("chunk lock poisoned"));
            }
            let Some(center_chunk) = loaded
                .iter()
                .position(|(p, _)| *p == center)
                .map(|i| &*guards[i])
            else {
                return Vec::new();
            };
            let mut region = BlockRegion::around(center_chunk, 2, |p| {
                loaded
                    .iter()
                    .position(|(candidate, _)| *candidate == p)
                    .map(|i| &*guards[i])
            });
            region.propagate_block_light();
            let has_skylight = center_chunk.has_skylight();
            if has_skylight {
                region.propagate_sky_light();
            }

            loaded
                .iter()
                .filter(|(p, _)| (p.x - center.x).abs() <= 1 && (p.z - center.z).abs() <= 1)
                .map(|(p, _)| {
                    let chunk = &*guards[loaded.iter().position(|(c, _)| c == p).unwrap()];
                    let block_layers =
                        region.extract_block_light(*p, chunk.min_y(), chunk.sections().len());
                    let sky_layers = if chunk.has_skylight() && has_skylight {
                        Some(region.extract_sky_light(*p, chunk.min_y(), chunk.sections().len()))
                    } else {
                        None
                    };
                    (*p, block_layers, sky_layers)
                })
                .collect()
        };

        // Write phase: store changed light and encode update packets (sorted lock order).
        let mut updates = Vec::new();
        for (pos, block_layers, sky_layers) in computed {
            let Some((_, handle)) = loaded.iter().find(|(p, _)| *p == pos) else {
                continue;
            };
            let mut chunk = handle.write().expect("chunk lock poisoned");
            let never_sent = chunk.block_light().is_none()
                && (!chunk.has_skylight() || chunk.sky_light().is_none());
            if never_sent {
                chunk.set_block_light(block_layers);
                if let Some(sky) = sky_layers {
                    chunk.set_sky_light(sky);
                }
                continue;
            }
            let block_changed = chunk.block_light() != Some(block_layers.as_slice());
            let sky_changed = chunk.has_skylight() && chunk.sky_light() != sky_layers.as_deref();
            if block_changed || sky_changed {
                let light =
                    ChunkLightData::compute_with_sky(&chunk, &block_layers, sky_layers.as_deref());
                let body = light.encode_light_update_packet(pos);
                chunk.set_block_light(block_layers);
                if let Some(sky) = sky_layers {
                    chunk.set_sky_light(sky);
                }
                updates.push((pos, body));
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
}
