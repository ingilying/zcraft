//! Lazy-loading, copy-on-write, LRU-bounded chunk cache with per-chunk lighting
//! and dirty tracking for Anvil persistence.
use super::{
    AnvilStorage, BlockPos, Chunk, ChunkGenerator, Neighborhood, chunk_light, is_uniform_template,
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

pub const DEFAULT_MAX_CACHED_CHUNKS: usize = 4096;

/// Outcome of loading or generating a chunk outside the `ChunkStore` lock.
#[derive(Debug)]
pub(crate) enum LoadedChunk {
    /// Loaded from Anvil `.mca` on disk.
    Loaded(Arc<Chunk>),
    /// Absent on disk (or no storage configured); freshly generated.
    Absent(Arc<Chunk>),
    /// Failed to load from Anvil due to corruption or I/O error; read-only fallback.
    Failed(Arc<Chunk>),
}

/// Load a chunk from Anvil or generate it via `ChunkGenerator` **without holding any lock**.
pub(crate) fn load_or_generate_uncached(
    generator: &dyn ChunkGenerator,
    storage: Option<&AnvilStorage>,
    coords: [i32; 2],
) -> LoadedChunk {
    match storage {
        Some(storage) => match storage.load_chunk(coords[0], coords[1]) {
            Ok(Some(chunk)) => LoadedChunk::Loaded(Arc::new(chunk)),
            Ok(None) => LoadedChunk::Absent(generator.generate_chunk(coords[0], coords[1])),
            Err(error) => {
                tracing::error!(
                    cx = coords[0],
                    cz = coords[1],
                    %error,
                    "failed to load Anvil chunk; using read-only fallback without overwriting disk"
                );
                LoadedChunk::Failed(generator.generate_chunk(coords[0], coords[1]))
            }
        },
        None => LoadedChunk::Absent(generator.generate_chunk(coords[0], coords[1])),
    }
}

/// Compute chunk lighting from a 3x3 neighborhood **without holding any lock**.
/// Returns `(light_payload, is_default_template)`.
pub(crate) fn compute_light_uncached(
    generator: &dyn ChunkGenerator,
    neighborhood: &Neighborhood,
) -> (Arc<[u8]>, bool) {
    let fast = generator
        .default_chunk()
        .zip(generator.default_light_payload());
    let is_default = fast.is_some_and(|(tpl, _)| is_uniform_template(neighborhood, tpl));
    let computed = chunk_light(neighborhood, fast);
    (computed, is_default)
}

/// Encode full Chunk Data + Update Light payload **without holding any lock**.
pub(crate) fn encode_payload_uncached(
    generator: &dyn ChunkGenerator,
    neighborhood: &Neighborhood,
    light: &Arc<[u8]>,
) -> Arc<[u8]> {
    if let (Some(tpl), Some(default_payload)) = (
        generator.default_chunk(),
        generator.default_terrain_payload(),
    ) && is_uniform_template(neighborhood, tpl)
    {
        return default_payload.clone();
    }
    neighborhood[1][1].encode_payload(light)
}

#[derive(Debug)]
pub(crate) struct ChunkStore {
    generator: Arc<dyn ChunkGenerator>,
    storage: Option<AnvilStorage>,
    chunks: HashMap<[i32; 2], Arc<Chunk>>,
    light_cache: HashMap<[i32; 2], Arc<[u8]>>,
    dirty: HashSet<[i32; 2]>,
    /// Chunks that failed to load from Anvil due to corruption or I/O error.
    /// Served from a temporary in-memory fallback and never persisted back to
    /// disk so the original on-disk data is never silently overwritten.
    load_failed: HashSet<[i32; 2]>,
    /// Deterministic index of loaded furnaces that currently need ticking
    /// (burning, cooling down, or holding valid fuel + smeltable input).
    active_furnaces: BTreeSet<BlockPos>,
    access_order: HashMap<[i32; 2], u64>,
    access_clock: u64,
    max_cached_chunks: usize,
}

impl ChunkStore {
    pub(crate) fn new(generator: Arc<dyn ChunkGenerator>, storage: Option<AnvilStorage>) -> Self {
        Self::with_capacity(generator, storage, DEFAULT_MAX_CACHED_CHUNKS)
    }

    pub(crate) fn with_capacity(
        generator: Arc<dyn ChunkGenerator>,
        storage: Option<AnvilStorage>,
        max_cached_chunks: usize,
    ) -> Self {
        Self {
            generator,
            storage,
            chunks: HashMap::new(),
            light_cache: HashMap::new(),
            dirty: HashSet::new(),
            load_failed: HashSet::new(),
            active_furnaces: BTreeSet::new(),
            access_order: HashMap::new(),
            access_clock: 0,
            max_cached_chunks: max_cached_chunks.max(16),
        }
    }

    fn mark_chunk_dirty(&mut self, coords: [i32; 2]) {
        if !self.load_failed.contains(&coords) {
            self.dirty.insert(coords);
        }
    }

    pub(crate) fn cached_len(&self) -> usize {
        self.chunks.len()
    }

    #[cfg(test)]
    pub(crate) fn dirty_len(&self) -> usize {
        self.dirty.len()
    }

    /// High-water mark for dirty chunks that triggers background incremental writeback.
    pub(crate) fn dirty_flush_threshold(&self) -> usize {
        (self.max_cached_chunks / 2).max(8)
    }

    /// True when dirty chunks have reached the incremental writeback threshold.
    pub(crate) fn needs_dirty_flush(&self) -> bool {
        self.storage.is_some() && self.dirty.len() >= self.dirty_flush_threshold()
    }

    /// True when clean LRU eviction alone could not keep `chunks.len() <= max_cached_chunks`
    /// because too many cached chunks are still dirty.
    pub(crate) fn is_over_capacity(&self) -> bool {
        self.storage.is_some() && self.chunks.len() > self.max_cached_chunks
    }

    /// Recommended synchronous writeback batch size when applying loader backpressure.
    pub(crate) fn backpressure_batch_size(&self) -> usize {
        let target = self.max_cached_chunks - self.max_cached_chunks / 8;
        self.chunks
            .len()
            .saturating_sub(target)
            .max(self.max_cached_chunks / 4)
            .max(1)
    }

    fn touch(&mut self, coords: [i32; 2]) {
        self.access_clock = self.access_clock.wrapping_add(1);
        self.access_order.insert(coords, self.access_clock);
    }

    pub(crate) fn evict_if_needed(&mut self) {
        if self.chunks.len() <= self.max_cached_chunks {
            return;
        }
        let target = self.max_cached_chunks - self.max_cached_chunks / 8;
        let mut candidates: Vec<([i32; 2], u64)> = self
            .chunks
            .keys()
            .filter(|coords| !self.dirty.contains(*coords))
            .map(|&coords| (coords, self.access_order.get(&coords).copied().unwrap_or(0)))
            .collect();
        if candidates.is_empty() {
            return;
        }
        candidates.sort_unstable_by_key(|&(_, tick)| tick);
        let to_remove = self.chunks.len().saturating_sub(target);
        for (coords, _) in candidates.into_iter().take(to_remove) {
            self.chunks.remove(&coords);
            self.access_order.remove(&coords);
            self.light_cache.remove(&coords);
            self.load_failed.remove(&coords);
        }
        if !self.active_furnaces.is_empty() {
            let chunks = &self.chunks;
            self.active_furnaces
                .retain(|pos| chunks.contains_key(&pos.chunk()));
        }
    }

    /// Fast-path cache lookup under a short lock (no disk I/O or generation).
    pub(crate) fn peek_cached(&mut self, coords: [i32; 2]) -> Option<Arc<Chunk>> {
        let chunk = self.chunks.get(&coords)?.clone();
        self.touch(coords);
        Some(chunk)
    }

    /// Commit a chunk loaded/generated outside the lock. If another thread
    /// already populated `coords` in the meantime, keeps the existing
    /// authoritative entry so concurrent edits are never clobbered.
    pub(crate) fn commit_loaded(&mut self, coords: [i32; 2], loaded: LoadedChunk) -> Arc<Chunk> {
        if let Some(existing) = self.chunks.get(&coords).cloned() {
            self.touch(coords);
            return existing;
        }
        let chunk = match loaded {
            LoadedChunk::Loaded(chunk) => {
                self.load_failed.remove(&coords);
                chunk
            }
            LoadedChunk::Absent(chunk) => {
                self.load_failed.remove(&coords);
                if self.storage.is_some() {
                    self.mark_chunk_dirty(coords);
                }
                chunk
            }
            LoadedChunk::Failed(chunk) => {
                self.load_failed.insert(coords);
                self.dirty.remove(&coords);
                chunk
            }
        };
        for (&pos, be) in chunk.block_entities() {
            if let super::BlockEntity::Furnace(data) = be
                && furnace_needs_tick(data)
            {
                self.active_furnaces.insert(BlockPos(pos));
            }
        }
        self.chunks.insert(coords, chunk.clone());
        self.touch(coords);
        self.evict_if_needed();
        chunk
    }

    /// Return the chunk at `coords`, lazily loading from Anvil `.mca` on first
    /// access or generating via `ChunkGenerator` if absent on disk.
    ///
    /// If loading fails due to corruption or an I/O error, the chunk is served
    /// from an in-memory fallback and quarantined in `load_failed` so it will
    /// never be marked dirty or overwrite the existing on-disk region data.
    pub(crate) fn get_or_load(&mut self, coords: [i32; 2]) -> Arc<Chunk> {
        if let Some(chunk) = self.peek_cached(coords) {
            return chunk;
        }
        let loaded = load_or_generate_uncached(&*self.generator, self.storage.as_ref(), coords);
        self.commit_loaded(coords, loaded)
    }

    /// Return cached light for `coords` without computing it.
    pub(crate) fn peek_light(&self, coords: [i32; 2]) -> Option<Arc<[u8]>> {
        self.light_cache.get(&coords).cloned()
    }

    /// Commit light computed outside the lock if the 3x3 neighborhood around
    /// `coords` has not been mutated since the snapshot was taken.
    pub(crate) fn commit_light_if_unchanged(
        &mut self,
        coords: [i32; 2],
        neighborhood: &Neighborhood,
        light: Arc<[u8]>,
        is_default: bool,
    ) -> Arc<[u8]> {
        if let Some(cached) = self.light_cache.get(&coords) {
            return cached.clone();
        }
        let unchanged = (0..3).all(|dz| {
            (0..3).all(|dx| {
                let nc = [coords[0] + dx as i32 - 1, coords[1] + dz as i32 - 1];
                self.chunks
                    .get(&nc)
                    .is_some_and(|cur| Arc::ptr_eq(cur, &neighborhood[dz][dx]))
            })
        });
        if unchanged && !is_default {
            self.light_cache.insert(coords, light.clone());
        }
        light
    }

    pub(crate) fn neighborhood(&mut self, [cx, cz]: [i32; 2]) -> Neighborhood {
        std::array::from_fn(|dz| {
            std::array::from_fn(|dx| self.get_or_load([cx + dx as i32 - 1, cz + dz as i32 - 1]))
        })
    }

    fn fast_path(&self) -> Option<(&Arc<Chunk>, &Arc<[u8]>)> {
        Some((
            self.generator.default_chunk()?,
            self.generator.default_light_payload()?,
        ))
    }

    /// Return cached light for `coords`, computing and caching it once if needed.
    pub(crate) fn light_for(&mut self, coords: [i32; 2], neighborhood: &Neighborhood) -> Arc<[u8]> {
        if let Some(cached) = self.light_cache.get(&coords) {
            return cached.clone();
        }
        let fast = self.fast_path();
        let is_default = fast.is_some_and(|(tpl, _)| is_uniform_template(neighborhood, tpl));
        let computed = chunk_light(neighborhood, fast);
        if !is_default {
            self.light_cache.insert(coords, computed.clone());
        }
        computed
    }

    /// Return currently cached light if present, otherwise compute without mutating cache.
    pub(crate) fn cached_or_current_light(&mut self, coords: [i32; 2]) -> Arc<[u8]> {
        if let Some(cached) = self.light_cache.get(&coords) {
            return cached.clone();
        }
        let neighborhood = self.neighborhood(coords);
        chunk_light(&neighborhood, self.fast_path())
    }

    /// Recompute light for `coords` after edits and update or evict its cache entry.
    pub(crate) fn recompute_light(&mut self, coords: [i32; 2]) -> Arc<[u8]> {
        let neighborhood = self.neighborhood(coords);
        let fast = self.fast_path();
        let is_default = fast.is_some_and(|(tpl, _)| is_uniform_template(&neighborhood, tpl));
        let computed = chunk_light(&neighborhood, fast);
        if is_default {
            self.light_cache.remove(&coords);
        } else {
            self.light_cache.insert(coords, computed.clone());
        }
        computed
    }

    pub(crate) fn get_block(&mut self, pos: BlockPos) -> i32 {
        let chunk = self.get_or_load(pos.chunk());
        let (lx, y, lz) = pos.local();
        chunk.get_block(lx, y, lz)
    }

    /// Set a block via copy-on-write on the chunk `Arc`. Returns `true` if changed.
    pub(crate) fn set_block(&mut self, pos: BlockPos, state: i32) -> bool {
        let coords = pos.chunk();
        let (lx, y, lz) = pos.local();
        let _ = self.get_or_load(coords);
        let chunk = self.chunks.get_mut(&coords).expect("chunk just loaded");
        if chunk.get_block(lx, y, lz) == state {
            return false;
        }
        let changed = Arc::make_mut(chunk).set_block(lx, y, lz, state);
        if changed {
            if !is_chest_state(state) && !is_furnace_state(state) {
                Arc::make_mut(chunk).remove_block_entity(pos.0);
            }
            if !is_furnace_state(state) {
                self.active_furnaces.remove(&pos);
            }
            self.mark_chunk_dirty(coords);
            self.touch(coords);
        }
        changed
    }

    pub(crate) fn chest_items(
        &mut self,
        pos: BlockPos,
    ) -> Option<[Option<crate::game::ItemStack>; super::CHEST_SLOTS]> {
        let coords = pos.chunk();
        let chunk = self.get_or_load(coords);
        let (lx, y, lz) = pos.local();
        if !is_chest_state(chunk.get_block(lx, y, lz)) {
            return None;
        }
        match chunk.block_entity(pos.0) {
            Some(super::BlockEntity::Chest { items }) => Some(**items),
            _ => Some([None; super::CHEST_SLOTS]),
        }
    }

    pub(crate) fn update_chest(
        &mut self,
        pos: BlockPos,
        mutate: impl FnOnce(&mut [Option<crate::game::ItemStack>; super::CHEST_SLOTS]) -> bool,
    ) -> Option<[Option<crate::game::ItemStack>; super::CHEST_SLOTS]> {
        let coords = pos.chunk();
        let _ = self.get_or_load(coords);
        let chunk = self.chunks.get_mut(&coords).expect("chunk just loaded");
        let (lx, y, lz) = pos.local();
        if !is_chest_state(chunk.get_block(lx, y, lz)) {
            return None;
        }
        let mut items = match chunk.block_entity(pos.0) {
            Some(super::BlockEntity::Chest { items }) => **items,
            _ => [None; super::CHEST_SLOTS],
        };
        if mutate(&mut items) {
            Arc::make_mut(chunk).set_block_entity(
                pos.0,
                super::BlockEntity::Chest {
                    items: Box::new(items),
                },
            );
            self.mark_chunk_dirty(coords);
            self.touch(coords);
        }
        Some(items)
    }

    pub(crate) fn furnace_data(&mut self, pos: BlockPos) -> Option<super::FurnaceData> {
        let coords = pos.chunk();
        let chunk = self.get_or_load(coords);
        let (lx, y, lz) = pos.local();
        if !is_furnace_state(chunk.get_block(lx, y, lz)) {
            return None;
        }
        match chunk.block_entity(pos.0) {
            Some(super::BlockEntity::Furnace(data)) => Some((**data).clone()),
            _ => Some(super::FurnaceData::default()),
        }
    }

    pub(crate) fn update_furnace(
        &mut self,
        pos: BlockPos,
        mutate: impl FnOnce(&mut super::FurnaceData) -> bool,
    ) -> Option<super::FurnaceData> {
        let coords = pos.chunk();
        let _ = self.get_or_load(coords);
        let chunk = self.chunks.get_mut(&coords).expect("chunk just loaded");
        let (lx, y, lz) = pos.local();
        if !is_furnace_state(chunk.get_block(lx, y, lz)) {
            return None;
        }
        let mut data = match chunk.block_entity(pos.0) {
            Some(super::BlockEntity::Furnace(existing)) => (**existing).clone(),
            _ => super::FurnaceData::default(),
        };
        if mutate(&mut data) {
            let needs_tick = furnace_needs_tick(&data);
            Arc::make_mut(chunk)
                .set_block_entity(pos.0, super::BlockEntity::Furnace(Box::new(data.clone())));
            if needs_tick {
                self.active_furnaces.insert(pos);
            } else {
                self.active_furnaces.remove(&pos);
            }
            self.mark_chunk_dirty(coords);
            self.touch(coords);
        }
        Some(data)
    }

    /// Advance only active loaded furnaces by 1 tick (20 TPS) using `active_furnaces`.
    /// Returns `(pos, state_changed_to)` for furnaces whose progress or `lit` state changed.
    pub(crate) fn tick_furnaces(&mut self) -> Vec<(BlockPos, Option<i32>)> {
        if self.active_furnaces.is_empty() {
            return Vec::new();
        }
        let furnace_positions: Vec<BlockPos> = self.active_furnaces.iter().copied().collect();
        let mut updates = Vec::new();
        for pos in furnace_positions {
            let coords = pos.chunk();
            let Some(chunk) = self.chunks.get_mut(&coords) else {
                self.active_furnaces.remove(&pos);
                continue;
            };
            let (lx, y, lz) = pos.local();
            let current_state = chunk.get_block(lx, y, lz);
            if !is_furnace_state(current_state) {
                self.active_furnaces.remove(&pos);
                continue;
            }
            let Some(super::BlockEntity::Furnace(existing)) = chunk.block_entity(pos.0) else {
                self.active_furnaces.remove(&pos);
                continue;
            };
            let mut data = (**existing).clone();
            let was_lit = data.burn_time > 0;
            let mut changed = false;

            if data.burn_time > 0 {
                data.burn_time -= 1;
                changed = true;
            }

            if let Some((result, total)) = furnace_can_smelt(&data) {
                if data.cook_total != total {
                    data.cook_total = total;
                    changed = true;
                }
                if data.burn_time == 0
                    && let Some(mut fuel) = data.fuel
                    && let Some(burn) = crate::game::fuel_burn_ticks(fuel.item)
                {
                    data.burn_time = burn;
                    data.burn_total = burn;
                    if fuel.count > 1 {
                        fuel.count -= 1;
                        data.fuel = Some(fuel);
                    } else {
                        data.fuel = crate::game::container_remainder(fuel.item);
                    }
                    changed = true;
                }
                if data.burn_time > 0 {
                    data.cook_time = data.cook_time.saturating_add(1);
                    changed = true;
                    if data.cook_time >= data.cook_total {
                        data.cook_time = 0;
                        // Consume 1 input item.
                        if let Some(mut inp) = data.input {
                            if inp.count > 1 {
                                inp.count -= 1;
                                data.input = Some(inp);
                            } else {
                                data.input = None;
                            }
                        }
                        // Produce output item.
                        match data.output {
                            None => data.output = Some(result),
                            Some(mut out) => {
                                out.count += result.count;
                                data.output = Some(out);
                            }
                        }
                    }
                } else if data.cook_time > 0 {
                    data.cook_time = data.cook_time.saturating_sub(2);
                    changed = true;
                }
            } else if data.cook_time > 0 {
                data.cook_time = 0;
                changed = true;
            }

            let still_active = furnace_needs_tick(&data);
            if changed {
                let is_lit = data.burn_time > 0;
                let new_block_state = if was_lit != is_lit {
                    furnace_lit_state(current_state, is_lit)
                } else {
                    None
                };
                Arc::make_mut(chunk)
                    .set_block_entity(pos.0, super::BlockEntity::Furnace(Box::new(data)));
                self.mark_chunk_dirty(coords);
                updates.push((pos, new_block_state));
            }
            if !still_active {
                self.active_furnaces.remove(&pos);
            }
        }
        updates
    }

    pub(crate) fn drain_dirty(&mut self) -> Vec<([i32; 2], Arc<Chunk>)> {
        let coords: Vec<[i32; 2]> = self.dirty.drain().collect();
        coords
            .into_iter()
            .filter(|c| !self.load_failed.contains(c))
            .filter_map(|c| self.chunks.get(&c).cloned().map(|chunk| (c, chunk)))
            .collect()
    }

    /// Drain up to `max_chunks` least-recently-used dirty chunks for incremental writeback.
    pub(crate) fn take_oldest_dirty(&mut self, max_chunks: usize) -> Vec<([i32; 2], Arc<Chunk>)> {
        if max_chunks == 0 || self.dirty.is_empty() {
            return Vec::new();
        }
        let mut candidates: Vec<([i32; 2], u64)> = self
            .dirty
            .iter()
            .copied()
            .filter(|c| !self.load_failed.contains(c))
            .map(|c| (c, self.access_order.get(&c).copied().unwrap_or(0)))
            .collect();
        candidates.sort_unstable_by_key(|&(_, tick)| tick);
        let mut out = Vec::with_capacity(candidates.len().min(max_chunks));
        for (coords, _) in candidates.into_iter().take(max_chunks) {
            self.dirty.remove(&coords);
            if let Some(chunk) = self.chunks.get(&coords).cloned() {
                out.push((coords, chunk));
            }
        }
        out
    }

    pub(crate) fn mark_dirty(&mut self, chunks: impl IntoIterator<Item = [i32; 2]>) {
        for coords in chunks {
            self.mark_chunk_dirty(coords);
        }
    }
}

fn furnace_can_smelt(data: &super::FurnaceData) -> Option<(crate::game::ItemStack, u16)> {
    let (result, total) = crate::game::match_smelting(data.input)?;
    let fits = match data.output {
        None => true,
        Some(out) => {
            out.item == result.item
                && out.damage == result.damage
                && u16::from(out.count) + u16::from(result.count)
                    <= u16::from(out.definition().max_stack)
        }
    };
    fits.then_some((result, total))
}

fn furnace_needs_tick(data: &super::FurnaceData) -> bool {
    data.burn_time > 0
        || data.cook_time > 0
        || (data
            .fuel
            .is_some_and(|f| crate::game::fuel_burn_ticks(f.item).is_some())
            && furnace_can_smelt(data).is_some())
}

pub(crate) fn is_chest_state(state: i32) -> bool {
    crate::game::registry()
        .state_by_id(state)
        .is_some_and(|(_, def, _)| {
            def.name == "minecraft:chest" || def.name == "minecraft:trapped_chest"
        })
}

pub(crate) fn is_furnace_state(state: i32) -> bool {
    crate::game::registry()
        .state_by_id(state)
        .is_some_and(|(_, def, _)| def.name == "minecraft:furnace")
}

fn furnace_lit_state(current: i32, lit: bool) -> Option<i32> {
    let reg = crate::game::registry();
    let (_, def, sdef) = reg.state_by_id(current)?;
    if def.name != "minecraft:furnace" {
        return None;
    }
    let mut props: std::collections::BTreeMap<String, String> = sdef
        .properties
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    props.insert("lit".into(), if lit { "true" } else { "false" }.into());
    reg.resolve_state(&def.name, &props)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::FlatGenerator;

    #[test]
    fn lru_evicts_clean_chunks_but_retains_dirty_chunks() {
        let generator = Arc::new(FlatGenerator::default());
        let mut store = ChunkStore::with_capacity(generator, None, 16);

        // Edit chunk [0, 0] so it becomes dirty.
        assert!(store.set_block(BlockPos([1, 64, 1]), crate::game::GLASS_STATE));

        // Touch 30 other clean chunks to exceed capacity (16).
        for x in 1..=30 {
            let _ = store.get_or_load([x, 0]);
        }

        // Cache stays bounded and never evicts the dirty chunk [0, 0].
        assert!(store.cached_len() <= 16);
        assert_eq!(
            store.get_block(BlockPos([1, 64, 1])),
            crate::game::GLASS_STATE
        );
    }

    #[test]
    fn furnace_smelts_raw_iron_with_coal_and_toggles_lit_state() {
        let generator = Arc::new(FlatGenerator::default());
        let mut store = ChunkStore::new(generator, None);
        let pos = BlockPos([3, 64, 3]);
        let furnace_state = crate::game::block_by_name("furnace").unwrap().default_state;
        store.set_block(pos, furnace_state);

        let raw_iron = crate::game::Item::by_name("raw_iron").unwrap();
        let coal = crate::game::Item::by_name("coal").unwrap();
        store.update_furnace(pos, |f| {
            f.input = crate::game::ItemStack::new(raw_iron, 1);
            f.fuel = crate::game::ItemStack::new(coal, 1);
            true
        });

        let mut saw_lit = false;
        for _ in 0..200 {
            for (p, new_state) in store.tick_furnaces() {
                if p == pos
                    && let Some(st) = new_state
                {
                    store.set_block(pos, st);
                    saw_lit = true;
                }
            }
        }
        assert!(saw_lit);
        let data = store.furnace_data(pos).unwrap();
        assert!(data.input.is_none());
        assert!(data.fuel.is_none());
        assert_eq!(
            data.output.unwrap().definition().name,
            "minecraft:iron_ingot"
        );
        // Once fuel finishes burning (1 coal = 1600 ticks), the furnace must drop out of active_furnaces.
        for _ in 0..1500 {
            let _ = store.tick_furnaces();
        }
        assert!(
            store.active_furnaces.is_empty(),
            "idle furnace should deactivate from active_furnaces index"
        );
        // Breaking an active furnace immediately removes it from active_furnaces.
        store.update_furnace(pos, |f| {
            f.input = crate::game::ItemStack::new(raw_iron, 1);
            f.fuel = crate::game::ItemStack::new(coal, 1);
            true
        });
        assert!(store.active_furnaces.contains(&pos));
        store.set_block(pos, crate::game::AIR_STATE);
        assert!(!store.active_furnaces.contains(&pos));
    }

    #[test]
    fn failed_chunk_load_never_marks_dirty_or_overwrites_disk() {
        let dir =
            std::env::temp_dir().join(format!("zcraft-corrupt-chunk-{}", rand::random::<u64>()));
        let region_dir = dir.join("region");
        std::fs::create_dir_all(&region_dir).unwrap();
        let mca_path = region_dir.join("r.0.0.mca");

        // Build a valid 8 KiB header + 1 sector with corrupted zlib payload for chunk [0, 0].
        let mut raw = vec![0u8; 3 * 4096];
        // Location table entry 0 (chunk [0, 0]): offset = 2, sector_count = 1.
        raw[0..4].copy_from_slice(&((2u32 << 8) | 1u32).to_be_bytes());
        // Sector 2: length = 16, compression = 2 (zlib), followed by invalid zlib bytes.
        let s2 = 2 * 4096;
        raw[s2..s2 + 4].copy_from_slice(&16u32.to_be_bytes());
        raw[s2 + 4] = 2;
        raw[s2 + 5..s2 + 20].fill(0xde);
        std::fs::write(&mca_path, &raw).unwrap();

        let storage = AnvilStorage::new(&dir);
        let generator = Arc::new(FlatGenerator::default());
        let mut store = ChunkStore::new(generator, Some(storage.clone()));

        // Loading the corrupted chunk [0, 0] falls back in memory without marking dirty.
        let _ = store.get_or_load([0, 0]);
        assert!(store.drain_dirty().is_empty());

        // Even subsequent edits to [0, 0] must NOT mark it dirty or overwrite the .mca file.
        assert!(store.set_block(BlockPos([1, 64, 1]), crate::game::GLASS_STATE));
        assert!(store.drain_dirty().is_empty());

        // Meanwhile, a genuinely absent chunk [1, 0] IS marked dirty as newly generated.
        let _ = store.get_or_load([1, 0]);
        let dirty = store.drain_dirty();
        assert_eq!(dirty.len(), 1);
        assert_eq!(dirty[0].0, [1, 0]);

        // On-disk corrupted region file bytes remain untouched.
        assert_eq!(std::fs::read(&mca_path).unwrap(), raw);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
