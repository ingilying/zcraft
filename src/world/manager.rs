//! Async chunk manager with dedicated RegionFile I/O worker, concurrent load deduplication,
//! in-memory chunk cache, dirty-chunk flushing, and view-distance diff calculation.
//!
//! Inspired by Paper / Moonrise `RegionFileIOThread` and `ServerChunkCache`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{Mutex, RwLock, mpsc, oneshot};

use crate::core::ChunkPos;

use super::anvil::RegionStorage;
use super::chunk::Chunk;
use super::error::{Result, WorldError};
use super::generator::ChunkGenerator;

/// Shared handle to a loaded chunk protected by an async `RwLock`.
pub type ChunkHandle = Arc<RwLock<Chunk>>;

enum IoCommand {
    Load {
        pos: ChunkPos,
        reply: oneshot::Sender<Result<Option<Chunk>>>,
    },
    Save {
        chunk: Chunk,
        reply: oneshot::Sender<Result<()>>,
    },
    Shutdown,
}

struct IoWorker {
    tx: mpsc::UnboundedSender<IoCommand>,
}

impl IoWorker {
    fn spawn(region_dir: PathBuf) -> Result<Self> {
        let mut storage = RegionStorage::open(&region_dir)?;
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
                chunk,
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
}

impl ChunkManager {
    /// Creates an in-memory-only `ChunkManager` (no disk persistence).
    pub fn in_memory(generator: Arc<dyn ChunkGenerator>) -> Self {
        Self {
            chunks: RwLock::new(HashMap::new()),
            in_flight: Mutex::new(HashMap::new()),
            generator,
            io: None,
        }
    }

    /// Creates a disk-backed `ChunkManager` reading/writing `.mca` files in `region_dir`
    /// on a dedicated background I/O thread.
    pub fn with_region_dir(
        region_dir: PathBuf,
        generator: Arc<dyn ChunkGenerator>,
    ) -> Result<Self> {
        let io = IoWorker::spawn(region_dir)?;
        Ok(Self {
            chunks: RwLock::new(HashMap::new()),
            in_flight: Mutex::new(HashMap::new()),
            generator,
            io: Some(io),
        })
    }

    /// Generates all uncached chunks in `positions` in parallel across Rayon worker threads
    /// without blocking the Tokio runtime, inserting them into the chunk cache.
    pub async fn preload_chunks_parallel(&self, positions: &[ChunkPos]) -> usize {
        let missing: Vec<ChunkPos> = {
            let guard = self.chunks.read().await;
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
        let mut guard = self.chunks.write().await;
        for (pos, chunk) in generated {
            guard
                .entry(pos)
                .or_insert_with(|| Arc::new(RwLock::new(chunk)));
        }
        count
    }

    /// Returns a loaded chunk immediately if cached, or loads it from disk / generates it
    /// asynchronously without blocking the caller's executor. Concurrent requests for the
    /// same `ChunkPos` are deduplicated into a single load/generation task.
    pub async fn get_or_load_chunk(&self, pos: ChunkPos) -> Result<ChunkHandle> {
        // 1. Fast path: already cached
        if let Some(handle) = self.chunks.read().await.get(&pos).cloned() {
            return Ok(handle);
        }

        // 2. Deduplication check
        let waiter_rx = {
            let mut inflight = self.in_flight.lock().await;
            // Re-check cache under lock to avoid race with just-finished load
            if let Some(handle) = self.chunks.read().await.get(&pos).cloned() {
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
                self.chunks.write().await.insert(pos, Arc::clone(&handle));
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

        result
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

        let handles: Vec<ChunkHandle> = self.chunks.read().await.values().cloned().collect();
        let mut saved = 0usize;

        for handle in handles {
            let snapshot = {
                let mut guard = handle.write().await;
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
        self.chunks.read().await.len()
    }

    /// Loads `pos` if needed and returns its cached MC 26.3 chunk packet bytes (`Arc<[u8]>`).
    /// Uses a shared read-lock fast path so concurrent players never contend on cached chunks.
    pub async fn encode_chunk_cached(&self, pos: ChunkPos) -> Result<Arc<[u8]>> {
        let handle = self.get_or_load_chunk(pos).await?;
        if let Some(cached) = handle.read().await.get_cached_packet() {
            return Ok(cached);
        }
        Ok(handle.write().await.cached_chunk_with_light_packet())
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
            handle.write().await.set_block(4, 20, 7, 14); // cobblestone
            assert_eq!(mgr.save_dirty_chunks().await.unwrap(), 1);
            assert_eq!(mgr.save_dirty_chunks().await.unwrap(), 0);
            mgr.shutdown();
        }

        {
            let mgr =
                ChunkManager::with_region_dir(dir.clone(), Arc::new(SuperflatGenerator::default()))
                    .unwrap();
            let handle = mgr.get_or_load_chunk(pos).await.unwrap();
            assert_eq!(handle.read().await.get_block(4, 20, 7), 14);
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
}
