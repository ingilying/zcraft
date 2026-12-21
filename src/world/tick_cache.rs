//! Synchronous per-tick chunk cache (`TickChunkCache`) eliminating `.await` and outer-map
//! contention on hot gameplay paths (fluid/redstone, mob pathfinding, projectiles, spawning).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::core::{BlockPos, ChunkPos};

use super::manager::{ChunkHandle, ChunkManager};

/// Per-tick synchronous view over loaded chunks with a 1-slot spatial locality cache.
///
/// Adjacent block queries within the same 16x16 chunk column hit `last_pos`/`last_handle`
/// without hashing into the map, and every block mutation records its chunk in
/// `modified_chunks` so lighting can be recomputed once per unique chunk at tick end.
pub struct TickChunkCache {
    manager: Option<Arc<ChunkManager>>,
    handles: HashMap<ChunkPos, ChunkHandle>,
    last_pos: Option<ChunkPos>,
    last_handle: Option<ChunkHandle>,
    modified_chunks: HashSet<ChunkPos>,
}

impl TickChunkCache {
    /// Creates a cache backed by `manager`, snapshotting all currently loaded chunk handles.
    pub fn new(manager: Arc<ChunkManager>) -> Self {
        let handles = manager.snapshot_loaded_handles();
        Self {
            manager: Some(manager),
            handles,
            last_pos: None,
            last_handle: None,
            modified_chunks: HashSet::new(),
        }
    }

    /// Creates a standalone cache over an explicit set of pre-fetched chunk handles
    /// (used by `RegionScheduler` to isolate disjoint chunk regions without touching the global map).
    pub fn from_handles(handles: HashMap<ChunkPos, ChunkHandle>) -> Self {
        Self {
            manager: None,
            handles,
            last_pos: None,
            last_handle: None,
            modified_chunks: HashSet::new(),
        }
    }

    /// Returns a cloned handle to `pos` if loaded, using the 1-slot locality cache first.
    #[inline]
    pub fn get_handle(&mut self, pos: ChunkPos) -> Option<ChunkHandle> {
        if self.last_pos == Some(pos) {
            return self.last_handle.clone();
        }
        if let Some(handle) = self.handles.get(&pos) {
            let cloned = Arc::clone(handle);
            self.last_pos = Some(pos);
            self.last_handle = Some(Arc::clone(&cloned));
            return Some(cloned);
        }
        if let Some(manager) = &self.manager
            && let Some(handle) = manager.get_loaded_sync(pos)
        {
            self.handles.insert(pos, Arc::clone(&handle));
            self.last_pos = Some(pos);
            self.last_handle = Some(Arc::clone(&handle));
            return Some(handle);
        }
        None
    }

    /// Synchronously reads the block state ID at `pos` (`0` / air if chunk is not loaded).
    #[inline]
    pub fn get_block(&mut self, pos: BlockPos) -> u32 {
        let cpos = pos.chunk_pos();
        let Some(handle) = self.get_handle(cpos) else {
            return 0;
        };
        let chunk = handle.read().expect("chunk lock poisoned");
        chunk.get_block(
            pos.x.rem_euclid(16) as usize,
            pos.y,
            pos.z.rem_euclid(16) as usize,
        )
    }

    /// Synchronously sets the block state ID at `pos`, returning the previous state if the chunk
    /// is loaded and `pos.y` is in bounds. Records `pos.chunk_pos()` in `modified_chunks` on change.
    #[inline]
    pub fn set_block(&mut self, pos: BlockPos, state_id: u32) -> Option<u32> {
        let cpos = pos.chunk_pos();
        let handle = self.get_handle(cpos)?;
        let old = {
            let mut chunk = handle.write().expect("chunk lock poisoned");
            chunk.set_block(
                pos.x.rem_euclid(16) as usize,
                pos.y,
                pos.z.rem_euclid(16) as usize,
                state_id,
            )?
        };
        if old != state_id {
            self.modified_chunks.insert(cpos);
        }
        Some(old)
    }

    /// Synchronously reads the sky light level (`0..=15`) at `pos`.
    #[inline]
    pub fn get_sky_light(&mut self, pos: BlockPos) -> u8 {
        let cpos = pos.chunk_pos();
        let Some(handle) = self.get_handle(cpos) else {
            return 15;
        };
        let chunk = handle.read().expect("chunk lock poisoned");
        let Some(layers) = chunk.sky_light() else {
            return if chunk.has_skylight() { 15 } else { 0 };
        };
        let rel_y = pos.y - chunk.min_y();
        if rel_y < 0 {
            return 0;
        }
        let sec = (rel_y >> 4) as usize;
        let Some(layer) = layers.get(sec) else {
            return if chunk.has_skylight() { 15 } else { 0 };
        };
        layer.get(
            pos.x.rem_euclid(16) as usize,
            (rel_y & 15) as usize,
            pos.z.rem_euclid(16) as usize,
        )
    }

    /// Synchronously reads the block light level (`0..=15`) at `pos`.
    #[inline]
    pub fn get_block_light(&mut self, pos: BlockPos) -> u8 {
        let cpos = pos.chunk_pos();
        let Some(handle) = self.get_handle(cpos) else {
            return 0;
        };
        let chunk = handle.read().expect("chunk lock poisoned");
        let Some(layers) = chunk.block_light() else {
            return 0;
        };
        let rel_y = pos.y - chunk.min_y();
        if rel_y < 0 {
            return 0;
        }
        let sec = (rel_y >> 4) as usize;
        let Some(layer) = layers.get(sec) else {
            return 0;
        };
        layer.get(
            pos.x.rem_euclid(16) as usize,
            (rel_y & 15) as usize,
            pos.z.rem_euclid(16) as usize,
        )
    }

    /// Returns `true` if the block at `pos` is non-air.
    #[inline]
    pub fn is_solid(&mut self, pos: BlockPos) -> bool {
        self.get_block(pos) != 0
    }

    /// Chunks modified through `set_block` since creation or the last `take_modified_chunks`.
    pub fn modified_chunks(&self) -> &HashSet<ChunkPos> {
        &self.modified_chunks
    }

    /// Drains and returns all chunk positions modified through this cache.
    pub fn take_modified_chunks(&mut self) -> Vec<ChunkPos> {
        self.modified_chunks.drain().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::SuperflatGenerator;

    #[tokio::test]
    async fn tick_cache_sync_read_write_and_modified_tracking() {
        let mgr = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        mgr.get_or_load_chunk(ChunkPos::ZERO).await.unwrap();
        mgr.get_or_load_chunk(ChunkPos::new(1, 0)).await.unwrap();

        let mut cache = TickChunkCache::new(Arc::clone(&mgr));
        let p1 = BlockPos::new(3, 10, 4);
        let p2 = BlockPos::new(19, 10, 4);
        assert_eq!(cache.get_block(p1), 0);
        assert_eq!(cache.set_block(p1, 42), Some(0));
        assert_eq!(cache.get_block(p1), 42);
        assert_eq!(cache.set_block(p2, 99), Some(0));
        assert_eq!(cache.get_block(p2), 99);

        let modified = cache.take_modified_chunks();
        assert_eq!(modified.len(), 2);
        assert!(modified.contains(&ChunkPos::ZERO));
        assert!(modified.contains(&ChunkPos::new(1, 0)));

        // Verify mutations are visible directly through ChunkManager.
        let h = mgr.get_loaded_sync(ChunkPos::ZERO).unwrap();
        assert_eq!(h.read().unwrap().get_block(3, 10, 4), 42);
    }
}
