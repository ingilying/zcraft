#![allow(clippy::collapsible_if)]
//! World block access, neighbor tick scheduling, block entity sync, mining, placement,
//! and fluid/redstone simulation for `ServerLevel`.

mod bucket;
pub(super) use bucket::Bucket;
mod end_portal;
mod falling;
mod fluid_redstone;
mod interactions;
mod mining;
mod piston_tnt;
mod placement;
mod random_tick;

use crate::core::{BlockPos, Direction, GameRegistries};
use crate::protocol::packets::{encode_block_update, encode_level_event, ids};
use crate::world::{
    BlockEntity, BlockLightTable, Chunk, DIM_OVERWORLD, TagRegistry, TickKind, TickPriority,
};

use super::{DimensionWorld, OutboundPacket, ServerLevel};

/// Reusable single-dimension cache of loaded [`ChunkHandle`]s for synchronous read-only block
/// queries (e.g. A* pathfinding, environment checks, item physics).
///
/// Only `Some(handle)` is cached so unloaded chunks are always re-checked if newly loaded, and
/// block reads still go through the live `Chunk` lock so in-place block writes remain visible.
pub(in crate::server::level) struct ChunkReadCache<'a> {
    chunks: &'a crate::world::ChunkManager,
    last: Option<(crate::core::ChunkPos, crate::world::ChunkHandle)>,
    handles: std::collections::HashMap<crate::core::ChunkPos, crate::world::ChunkHandle>,
}

impl<'a> ChunkReadCache<'a> {
    pub(in crate::server::level) fn new(chunks: &'a crate::world::ChunkManager) -> Self {
        Self {
            chunks,
            last: None,
            handles: std::collections::HashMap::new(),
        }
    }

    #[inline]
    fn chunk_handle(&mut self, cpos: crate::core::ChunkPos) -> Option<&crate::world::ChunkHandle> {
        if let Some((last_pos, _)) = &self.last
            && *last_pos == cpos
        {
            return self.last.as_ref().map(|(_, h)| h);
        }
        if let Some(handle) = self.handles.get(&cpos) {
            self.last = Some((cpos, handle.clone()));
            return self.last.as_ref().map(|(_, h)| h);
        }
        let handle = self.chunks.get_loaded_sync(cpos)?;
        self.handles.insert(cpos, handle.clone());
        self.last = Some((cpos, handle));
        self.last.as_ref().map(|(_, h)| h)
    }

    pub(in crate::server::level) fn exposed_to_rain(&mut self, pos: BlockPos) -> bool {
        let Some(handle) = self.chunk_handle(pos.chunk_pos()) else {
            return false;
        };
        let chunk = handle.read().expect("chunk lock poisoned");
        let (x, z) = ((pos.x & 15) as usize, (pos.z & 15) as usize);
        let y = (pos.y - chunk.min_y()) as usize;
        let Some(section) = chunk.sections().get(y >> 4) else {
            return false;
        };
        let biome = section.get_biome(x >> 2, (y & 15) >> 2, z >> 2);
        crate::world::climate::precipitation_temperature(biome, pos).is_some_and(|t| t >= 0.15)
            && chunk
                .precipitation_surface(x, z)
                .is_none_or(|(top, _, _)| top < pos.y)
    }

    pub(in crate::server::level) fn is_loaded(&mut self, cpos: crate::core::ChunkPos) -> bool {
        self.chunk_handle(cpos).is_some()
    }

    #[inline]
    pub(in crate::server::level) fn get_block(&mut self, pos: BlockPos) -> u32 {
        let Some(handle) = self.chunk_handle(pos.chunk_pos()) else {
            return 0;
        };
        let (lx, _, lz) = pos.section_local();
        handle.read().expect("chunk lock poisoned").get_block(
            usize::from(lx),
            pos.y,
            usize::from(lz),
        )
    }
}

/// Multi-dimension wrapper around [`ChunkReadCache`] for synchronous loops spanning dimensions.
pub(in crate::server::level) struct DimChunkCache<'a> {
    dimensions: &'a std::collections::HashMap<String, DimensionWorld>,
    fallback: &'a crate::world::ChunkManager,
    last_dim: String,
    cache: Option<ChunkReadCache<'a>>,
}

impl<'a> DimChunkCache<'a> {
    pub(in crate::server::level) fn new(
        dimensions: &'a std::collections::HashMap<String, DimensionWorld>,
        fallback: &'a crate::world::ChunkManager,
    ) -> Self {
        Self {
            dimensions,
            fallback,
            last_dim: String::new(),
            cache: None,
        }
    }

    #[inline]
    pub(in crate::server::level) fn for_dim(&mut self, dim_id: &str) -> &mut ChunkReadCache<'a> {
        if self.cache.is_none() || self.last_dim != dim_id {
            self.last_dim.clear();
            self.last_dim.push_str(dim_id);
            let chunks = self
                .dimensions
                .get(dim_id)
                .map(|d| d.chunks.as_ref())
                .unwrap_or(self.fallback);
            self.cache = Some(ChunkReadCache::new(chunks));
        }
        self.cache.as_mut().expect("chunk cache initialized")
    }

    #[inline]
    pub(in crate::server::level) fn get_block(&mut self, dim_id: &str, pos: BlockPos) -> u32 {
        self.for_dim(dim_id).get_block(pos)
    }
}

/// Owned single-dimension chunk handle cache (`Arc<ChunkManager>`) usable across `&mut self` calls.
///
/// Caches only `Some(ChunkHandle)`; live `Chunk` locks are still acquired on reads so any in-place
/// block mutation (e.g. doors opened mid-tick) is observed immediately.
pub(in crate::server::level) struct OwnedChunkReadCache {
    chunks: std::sync::Arc<crate::world::ChunkManager>,
    // Four adjacent chunks occupy distinct slots even across negative coordinates.
    hot: [Option<(crate::core::ChunkPos, crate::world::ChunkHandle)>; 4],
    handles: std::collections::HashMap<crate::core::ChunkPos, crate::world::ChunkHandle>,
}

impl OwnedChunkReadCache {
    pub(in crate::server::level) fn new(
        chunks: std::sync::Arc<crate::world::ChunkManager>,
    ) -> Self {
        Self {
            chunks,
            hot: Default::default(),
            handles: std::collections::HashMap::new(),
        }
    }

    #[inline]
    fn chunk_handle(&mut self, cpos: crate::core::ChunkPos) -> Option<&crate::world::ChunkHandle> {
        let slot = &mut self.hot[((cpos.x & 1) | ((cpos.z & 1) << 1)) as usize];
        if !matches!(slot, Some((pos, _)) if *pos == cpos) {
            let handle = match self.handles.get(&cpos) {
                Some(handle) => handle.clone(),
                None => {
                    let handle = self.chunks.get_loaded_sync(cpos)?;
                    self.handles.insert(cpos, handle.clone());
                    handle
                }
            };
            *slot = Some((cpos, handle));
        }
        slot.as_ref().map(|(_, handle)| handle)
    }

    #[inline]
    pub(in crate::server::level) fn is_loaded(&mut self, cpos: crate::core::ChunkPos) -> bool {
        self.chunk_handle(cpos).is_some()
    }

    #[inline]
    pub(in crate::server::level) fn get_block(&mut self, pos: BlockPos) -> u32 {
        let Some(handle) = self.chunk_handle(pos.chunk_pos()) else {
            return 0;
        };
        let (lx, _, lz) = pos.section_local();
        handle.read().expect("chunk lock poisoned").get_block(
            usize::from(lx),
            pos.y,
            usize::from(lz),
        )
    }

    pub(in crate::server::level) fn contains_height(&mut self, pos: BlockPos) -> bool {
        self.chunk_handle(pos.chunk_pos()).is_some_and(|handle| {
            let chunk = handle.read().expect("chunk lock poisoned");
            (chunk.min_y()..chunk.max_y()).contains(&pos.y)
        })
    }

    pub(in crate::server::level) fn block_light(&mut self, pos: BlockPos) -> u8 {
        self.chunk_handle(pos.chunk_pos()).map_or(0, |handle| {
            handle.read().expect("chunk lock poisoned").block_light_at(
                pos.x as usize,
                pos.y,
                pos.z as usize,
            )
        })
    }

    #[inline]
    pub(in crate::server::level) fn get_sky_light(&mut self, pos: BlockPos) -> u8 {
        let Some(handle) = self.chunk_handle(pos.chunk_pos()) else {
            return 0;
        };
        let chunk = handle.read().expect("chunk lock poisoned");
        if !chunk.has_skylight() {
            return 0;
        }
        if pos.y < chunk.min_y() || pos.y >= chunk.max_y() {
            return 15;
        }
        let sec_idx = ((pos.y - chunk.min_y()) >> 4) as usize;
        let ly = ((pos.y - chunk.min_y()) & 15) as usize;
        let lx = (pos.x & 15) as usize;
        let lz = (pos.z & 15) as usize;
        chunk
            .sky_light()
            .and_then(|l| l.get(sec_idx))
            .map_or(15, |layer| layer.get(lx, ly, lz))
    }
}

/// Owned multi-dimension chunk handle cache usable across `&mut ServerLevel` mutations and awaits.
pub(in crate::server::level) struct OwnedDimChunkCache {
    by_dim: std::collections::HashMap<String, OwnedChunkReadCache>,
    fallback: OwnedChunkReadCache,
}

impl OwnedDimChunkCache {
    pub(in crate::server::level) fn new(
        dimensions: &std::collections::HashMap<String, DimensionWorld>,
        fallback: &std::sync::Arc<crate::world::ChunkManager>,
    ) -> Self {
        let by_dim = dimensions
            .iter()
            .map(|(k, d)| {
                (
                    k.clone(),
                    OwnedChunkReadCache::new(std::sync::Arc::clone(&d.chunks)),
                )
            })
            .collect();
        Self {
            by_dim,
            fallback: OwnedChunkReadCache::new(std::sync::Arc::clone(fallback)),
        }
    }

    #[inline]
    pub(in crate::server::level) fn for_dim(&mut self, dim_id: &str) -> &mut OwnedChunkReadCache {
        self.by_dim.get_mut(dim_id).unwrap_or(&mut self.fallback)
    }

    #[inline]
    pub(in crate::server::level) fn get_sky_light_if_dim(
        &mut self,
        dim_id: &str,
        pos: BlockPos,
    ) -> u8 {
        self.by_dim
            .get_mut(dim_id)
            .map_or(0, |c| c.get_sky_light(pos))
    }
}

/// Synchronously reads a loaded block state using disjoint borrows of `dimensions` and fallback
/// `chunks` so callers can iterate `EntityStore::split_mut()` without conflicting with `&self`.
pub(in crate::server::level) fn block_sync_in(
    dimensions: &std::collections::HashMap<String, DimensionWorld>,
    fallback: &crate::world::ChunkManager,
    dim_id: &str,
    pos: BlockPos,
) -> u32 {
    let chunks = dimensions
        .get(dim_id)
        .map(|d| d.chunks.as_ref())
        .unwrap_or(fallback);
    let Some(handle) = chunks.get_loaded_sync(pos.chunk_pos()) else {
        return 0;
    };
    let (lx, _, lz) = pos.section_local();
    handle
        .read()
        .expect("chunk lock poisoned")
        .get_block(usize::from(lx), pos.y, usize::from(lz))
}

impl ServerLevel {
    /// Teleports a dragon egg to a random air block with solid ground beneath it
    /// (`DragonEggBlock.teleport`), keeping its block state and emitting the 2015 level event.
    pub(in crate::server::level) async fn teleport_dragon_egg(
        &mut self,
        dim_id: &str,
        pos: BlockPos,
        state: u32,
    ) {
        use rand::Rng;

        let (min_y, max_y) = self
            .dimensions
            .get(dim_id)
            .map(|d| {
                (
                    d.dimension_type.min_y,
                    d.dimension_type.min_y + d.dimension_type.height,
                )
            })
            .unwrap_or((-64, 320));
        for _ in 0..1000 {
            let (dx, dy, dz) = {
                let mut rng = rand::thread_rng();
                (
                    rng.gen_range(0..16) - rng.gen_range(0..16),
                    rng.gen_range(0..8) - rng.gen_range(0..8),
                    rng.gen_range(0..16) - rng.gen_range(0..16),
                )
            };
            let test_pos = pos.offset(dx, dy, dz);
            if !placement::is_in_world_bounds(test_pos, min_y, max_y) {
                continue;
            }
            let test_state = self.get_world_block_in(dim_id, test_pos).await;
            if !is_dragon_egg_air_state(test_state) {
                continue;
            }
            let below = self
                .get_world_block_in(dim_id, test_pos.offset(0, -1, 0))
                .await;
            if is_dragon_egg_air_state(below) {
                continue;
            }
            self.broadcast_in_dimension(
                dim_id,
                OutboundPacket::new(
                    ids::PLAY_CB_LEVEL_EVENT,
                    encode_level_event(2015, pos, 0, false),
                ),
            );
            self.set_world_block_in(dim_id, test_pos, state).await;
            self.set_world_block_in(dim_id, pos, 0).await;
            return;
        }
    }

    pub async fn get_world_block(&self, pos: BlockPos) -> u32 {
        self.get_world_block_in(DIM_OVERWORLD, pos).await
    }

    pub fn get_world_block_sync(&self, dim_id: &str, pos: BlockPos) -> u32 {
        block_sync_in(&self.dimensions, &self.chunks, dim_id, pos)
    }

    pub async fn get_world_block_in(&self, dim_id: &str, pos: BlockPos) -> u32 {
        let chunks = self.chunks_for_dimension(dim_id);
        let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return 0;
        };
        let (lx, _, lz) = pos.section_local();
        handle.read().expect("chunk lock poisoned").get_block(
            usize::from(lx),
            pos.y,
            usize::from(lz),
        )
    }

    pub async fn set_world_block(&mut self, pos: BlockPos, block_state_id: u32) {
        self.set_world_block_in(DIM_OVERWORLD, pos, block_state_id)
            .await;
    }

    pub async fn set_world_block_in(&mut self, dim_id: &str, pos: BlockPos, block_state_id: u32) {
        self.set_world_block_in_inner(dim_id, pos, block_state_id, None)
            .await;
        if block_state_id == 0 || crate::entity::physics::is_water(block_state_id) {
            self.update_attachments(dim_id, pos).await;
        }
    }

    /// Process support loss iteratively so tall plants don't recurse through block writes.
    async fn update_attachments(&mut self, dim: &str, origin: BlockPos) {
        use crate::core::{BlockStateTable, Vec3};
        let regs = GameRegistries::global();
        let table = BlockStateTable::global();
        let mut pending = vec![origin];
        while let Some(changed) = pending.pop() {
            for dir in Direction::ALL {
                let pos = changed.relative(dir);
                let state = self.get_world_block_sync(dim, pos);
                if state == 0 {
                    continue;
                }
                let Some(name) = regs.block_name_static_from_state(state) else {
                    continue;
                };
                let multiface = matches!(
                    name,
                    "minecraft:glow_lichen" | "minecraft:sculk_vein" | "minecraft:resin_clump"
                );
                if multiface {
                    let faces = ["down", "up", "north", "south", "west", "east"];
                    let face = faces[dir.opposite() as usize];
                    if !table.has_property(state, face, "true") {
                        continue;
                    }
                    let next = table.with_property(state, face, "false");
                    if faces
                        .iter()
                        .any(|key| table.has_property(next, key, "true"))
                    {
                        self.set_world_block_in_inner(dim, pos, next, None).await;
                        continue;
                    }
                } else {
                    // Doors, beds and pointed dripstone have dedicated companion/update logic.
                    if name.ends_with("_door")
                        || name.ends_with("_bed")
                        || name == "minecraft:pointed_dripstone"
                    {
                        continue;
                    }
                    let mut checked = false;
                    let survives = crate::world::placement::can_survive(name, state, pos, |p| {
                        checked |= p == changed;
                        self.get_world_block_sync(dim, p)
                    });
                    if survives || !checked {
                        continue;
                    }
                }
                let replacement = if table.has_property(state, "waterlogged", "true") {
                    regs.block_state_id("minecraft:water").unwrap()
                } else {
                    0
                };
                self.set_world_block_in_inner(dim, pos, replacement, None)
                    .await;
                if self.get_world_block_sync(dim, pos) == state {
                    continue;
                }
                pending.push(pos);
                if !multiface {
                    let seed = crate::world::noise::coord_hash(
                        self.current_tick as i64,
                        pos.x,
                        pos.y,
                        pos.z,
                    );
                    for stack in self.gameplay_data.loot_tables.roll_block_drop(name, seed) {
                        self.spawn_block_drop(
                            dim,
                            stack,
                            Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
                        );
                    }
                }
            }
        }
    }

    async fn set_world_block_in_inner(
        &mut self,
        dim_id: &str,
        pos: BlockPos,
        block_state_id: u32,
        piston: Option<crate::world::chunk::PistonMove>,
    ) {
        if GameRegistries::global().block_name_static_from_state(block_state_id)
            == Some("minecraft:water")
            && self.evaporate_water(dim_id, pos)
        {
            return;
        }
        let chunks = self.chunks_for_dimension(dim_id);
        let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await else {
            return;
        };
        let (lx, _, lz) = pos.section_local();
        let mut released_bees = None;
        let previous = {
            let mut chunk = handle.write().expect("chunk lock poisoned");
            let res = chunk.set_block(usize::from(lx), pos.y, usize::from(lz), block_state_id);
            if res.is_some() {
                if let Some(state) = piston {
                    chunks.queue_piston(pos);
                    chunk.piston_destinations.insert(pos, state);
                }
                if !matches!(
                    GameRegistries::global().block_name_static_from_state(block_state_id),
                    Some("minecraft:beehive" | "minecraft:bee_nest")
                ) && let Some(BlockEntity::Beehive { bees }) = chunk.block_entity_mut(pos)
                {
                    released_bees = Some(std::mem::take(bees));
                }
                sync_block_entity_for_block(
                    &mut chunk,
                    pos,
                    block_state_id,
                    &self.gameplay_data.tags,
                );
            }
            res
        };

        let Some(previous_block) = previous else {
            return;
        };
        if let Some(bees) = released_bees {
            self.release_hive(dim_id, pos, bees);
        }
        self.notify_block_changed_for_navigation(dim_id, pos, previous_block, block_state_id);
        if let Some(name) = GameRegistries::global().block_name_from_state(block_state_id)
            && matches!(
                name.as_str(),
                "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker"
            )
        {
            self.mark_furnace_active(dim_id, pos);
        }

        // Only players that have the chunk loaded need the update; this also keeps hidden
        // Anti-Xray blocks from leaking to clients that never received the chunk.
        self.broadcast_chunk_in_dimension(
            dim_id,
            pos.chunk_pos(),
            OutboundPacket::new(
                ids::PLAY_CB_BLOCK_UPDATE,
                encode_block_update(pos, block_state_id as i32),
            ),
        );

        // Block light: re-propagate around the change and push updated sections.
        if BlockLightTable::global().has_different_light_properties(previous_block, block_state_id)
        {
            for (chunk_pos, body) in chunks.relight_around(pos.chunk_pos()).await {
                self.broadcast_chunk_in_dimension(
                    dim_id,
                    chunk_pos,
                    OutboundPacket::new(ids::PLAY_CB_LIGHT_UPDATE, body),
                );
            }
        }

        // Anti-Xray: reveal hidden blocks next to a newly opened position.
        if let Some(engine) = chunks.anti_xray().cloned()
            && engine.should_reveal(previous_block, block_state_id, pos)
        {
            for reveal in engine.reveal_positions(pos) {
                let state = self.get_world_block_in(dim_id, reveal).await;
                if engine.is_obfuscated(state) {
                    self.broadcast_chunk_in_dimension(
                        dim_id,
                        reveal.chunk_pos(),
                        OutboundPacket::new(
                            ids::PLAY_CB_BLOCK_UPDATE,
                            encode_block_update(reveal, state as i32),
                        ),
                    );
                }
            }
        }

        self.schedule_neighbor_updates(dim_id, pos, previous_block, block_state_id)
            .await;
        self.update_pointed_dripstone_after_change(dim_id, pos)
            .await;
    }

    /// Paper `SpeleothemBlock.updateShape`: refresh thickness and schedule support-failure ticks
    /// for pointed dripstone at `pos` and its vertical neighbours.
    async fn update_pointed_dripstone_after_change(&mut self, dim: &str, pos: BlockPos) {
        let candidates = [
            (pos, None),
            (pos.offset(0, 1, 0), Some(Direction::Down)),
            (pos.offset(0, -1, 0), Some(Direction::Up)),
        ];
        for (p, changed_dir) in candidates {
            let st = self.get_world_block_sync(dim, p);
            let Some(tip_dir) = crate::world::placement::pointed_dripstone_direction(st) else {
                continue;
            };
            let can_survive =
                crate::world::placement::pointed_dripstone_valid_placement(p, tip_dir, |q| {
                    self.get_world_block_sync(dim, q)
                });
            if changed_dir == Some(tip_dir.opposite()) && !can_survive {
                let delay = if tip_dir == Direction::Down { 2 } else { 1 };
                self.schedule_dim_tick(dim, p, TickKind::Block, delay, TickPriority::Normal);
                continue;
            }
            let merge =
                crate::world::placement::pointed_dripstone_thickness(st) == Some("tip_merge");
            let new_thickness =
                crate::world::placement::pointed_dripstone_thickness_for(p, tip_dir, merge, |q| {
                    self.get_world_block_sync(dim, q)
                });
            if crate::world::placement::pointed_dripstone_thickness(st) == Some(new_thickness) {
                continue;
            }
            let waterlogged = crate::core::BlockStateTable::global()
                .properties(st)
                .iter()
                .any(|(k, v)| k == "waterlogged" && v == "true");
            if let Some(new_state) = crate::world::placement::pointed_dripstone_state(
                tip_dir,
                new_thickness,
                waterlogged,
            ) {
                Box::pin(self.set_world_block_in_inner(dim, p, new_state, None)).await;
            }
        }
    }

    async fn schedule_neighbor_updates(
        &mut self,
        dim: &str,
        pos: BlockPos,
        previous_block: u32,
        block_state_id: u32,
    ) {
        if let Some((delay, kind)) = self.fluid_tick_in(dim, block_state_id) {
            self.schedule_dim_tick(dim, pos, kind, delay, TickPriority::Normal);
        }
        let regs = GameRegistries::global();
        let new_name = regs.block_name_static_from_state(block_state_id);
        if new_name == Some("minecraft:frogspawn") && previous_block != block_state_id {
            let delay = 3600
                + crate::world::noise::coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z)
                    % 8400;
            self.schedule_dim_tick(dim, pos, TickKind::Block, delay, TickPriority::Normal);
        }
        if new_name == Some("minecraft:fire") {
            self.schedule_dim_tick(
                dim,
                pos,
                TickKind::Block,
                30 + crate::world::noise::coord_hash(self.current_tick as i64, pos.x, pos.y, pos.z)
                    % 10,
                TickPriority::Normal,
            );
        }
        let lava = new_name == Some("minecraft:lava");
        let coolant = crate::entity::physics::is_water(block_state_id)
            || matches!(new_name, Some("minecraft:blue_ice" | "minecraft:soul_soil"));
        if lava {
            self.schedule_dim_tick(dim, pos, TickKind::Block, 1, TickPriority::Normal);
        }
        // Always wake adjacent fluids on any block change (handles both opening space and plugging sources).
        for dir in Direction::ALL {
            let nb = pos.relative(dir);
            let nb_id = self.get_world_block_in(dim, nb).await;
            if coolant && regs.block_name_static_from_state(nb_id) == Some("minecraft:lava") {
                self.schedule_dim_tick(dim, nb, TickKind::Block, 1, TickPriority::Normal);
            }
            if let Some((nb_delay, kind)) = self.fluid_tick_in(dim, nb_id) {
                self.schedule_dim_tick(dim, nb, kind, nb_delay, TickPriority::Normal);
            }
        }

        let is_observer = GameRegistries::global()
            .block_name_from_state(block_state_id)
            .as_deref()
            == Some("minecraft:observer");
        if self.sim_blocks.is_redstone_component(block_state_id)
            || self.sim_blocks.is_redstone_component(previous_block)
            || block_state_id == 0
        {
            if !is_observer {
                self.schedule_dim_tick(dim, pos, TickKind::Redstone, 1, TickPriority::High);
            }
            for dir in Direction::ALL {
                let nb = pos.relative(dir);
                let nb_id = self.get_world_block_in(dim, nb).await;
                if self.sim_blocks.is_redstone_component(nb_id)
                    && GameRegistries::global()
                        .block_name_from_state(nb_id)
                        .as_deref()
                        != Some("minecraft:observer")
                {
                    self.schedule_dim_tick(dim, nb, TickKind::Redstone, 1, TickPriority::High);
                }
            }
        }

        // Notify any adjacent Observer whose `facing` face looks directly at `pos`.
        for dir in Direction::ALL {
            let nb = pos.relative(dir);
            let nb_id = self.get_world_block_sync(dim, nb);
            if GameRegistries::global()
                .block_name_from_state(nb_id)
                .as_deref()
                == Some("minecraft:observer")
            {
                let facing_matches = crate::core::BlockStateTable::global()
                    .properties(nb_id)
                    .iter()
                    .find(|(k, _)| k == "facing")
                    .is_some_and(|(_, f)| match dir.opposite() {
                        Direction::Down => f == "down",
                        Direction::Up => f == "up",
                        Direction::North => f == "north",
                        Direction::South => f == "south",
                        Direction::West => f == "west",
                        Direction::East => f == "east",
                    });
                if facing_matches {
                    self.schedule_dim_tick(dim, nb, TickKind::Redstone, 1, TickPriority::High);
                }
            }
        }

        // Check bubble column support and gravity on this block and the block directly above it.
        for check_pos in [pos, pos.offset(0, 1, 0)] {
            let st = self.get_world_block_sync(dim, check_pos);
            if let Some((_, delay)) = self.column_change(dim, check_pos, st) {
                self.schedule_dim_tick(
                    dim,
                    check_pos,
                    TickKind::Block,
                    delay,
                    TickPriority::Normal,
                );
            }
            if let Some(name) = GameRegistries::global().block_name_from_state(st)
                && falling::is_gravity_block(&name)
            {
                self.schedule_dim_tick(dim, check_pos, TickKind::Block, 2, TickPriority::Normal);
            }
        }
    }

    fn fluid_tick_in(&self, dim: &str, state_id: u32) -> Option<(u64, TickKind)> {
        if crate::entity::physics::is_water(state_id) {
            return Some((crate::world::WATER_TICK_DELAY, TickKind::Water));
        }
        let name = GameRegistries::global().block_name_from_state(state_id)?;
        match name.as_str() {
            "minecraft:lava" => Some((
                if dim == "minecraft:the_nether" {
                    10
                } else {
                    crate::world::LAVA_TICK_DELAY
                },
                TickKind::Lava,
            )),
            _ => None,
        }
    }
}

fn sync_block_entity_for_block(
    chunk: &mut Chunk,
    pos: BlockPos,
    block_state_id: u32,
    tags: &TagRegistry,
) {
    let regs = GameRegistries::global();
    let Some(name) = regs.block_name_from_state(block_state_id) else {
        chunk.remove_block_entity(pos);
        return;
    };
    let is_sign = if tags.block_tag_count() > 0 {
        tags.has_block_tag("minecraft:all_signs", &name)
    } else {
        name.ends_with("_sign")
    };
    match name.as_str() {
        "minecraft:jukebox" => {
            if !matches!(chunk.block_entity(pos), Some(BlockEntity::Jukebox { .. })) {
                chunk.set_block_entity(
                    pos,
                    BlockEntity::Jukebox {
                        record: crate::entity::ItemStack::empty(),
                        end_tick: 0,
                    },
                );
            }
        }
        "minecraft:chest"
        | "minecraft:trapped_chest"
        | "minecraft:barrel"
        | "minecraft:dispenser"
        | "minecraft:dropper" => {
            if !matches!(chunk.block_entity(pos), Some(BlockEntity::Chest { .. })) {
                chunk.set_block_entity(pos, BlockEntity::new_chest());
            }
        }
        _ if name.ends_with("shulker_box")
            || TagRegistry::global().has_block_tag("minecraft:copper_chests", &name) =>
        {
            if !matches!(chunk.block_entity(pos), Some(BlockEntity::Chest { .. })) {
                chunk.set_block_entity(pos, BlockEntity::new_chest());
            }
        }
        "minecraft:brewing_stand" => {
            if !matches!(
                chunk.block_entity(pos),
                Some(BlockEntity::BrewingStand { .. })
            ) {
                chunk.set_block_entity(pos, BlockEntity::new_brewing_stand());
            }
        }
        "minecraft:beehive" | "minecraft:bee_nest" => {
            if !matches!(chunk.block_entity(pos), Some(BlockEntity::Beehive { .. })) {
                chunk.set_block_entity(pos, BlockEntity::Beehive { bees: Vec::new() });
            }
        }
        "minecraft:beacon" => {
            if !matches!(chunk.block_entity(pos), Some(BlockEntity::Beacon { .. })) {
                chunk.set_block_entity(pos, BlockEntity::new_beacon());
            }
        }
        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => {
            if !matches!(chunk.block_entity(pos), Some(BlockEntity::Furnace { .. })) {
                chunk.set_block_entity(pos, BlockEntity::new_furnace());
            }
        }
        "minecraft:hopper" => {
            if !matches!(chunk.block_entity(pos), Some(BlockEntity::Hopper { .. })) {
                chunk.set_block_entity(pos, BlockEntity::new_hopper());
            }
        }
        _ if is_sign => {
            if !matches!(chunk.block_entity(pos), Some(BlockEntity::Sign { .. })) {
                chunk.set_block_entity(pos, BlockEntity::new_sign());
            }
        }
        _ => {
            chunk.remove_block_entity(pos);
        }
    }
}

fn is_dragon_egg_air_state(state_id: u32) -> bool {
    matches!(
        GameRegistries::global()
            .block_name_from_state(state_id)
            .as_deref(),
        Some("minecraft:air" | "minecraft:cave_air")
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicI32;

    use tokio::sync::watch;
    use uuid::Uuid;

    use super::*;
    use crate::core::ChunkPos;
    use crate::protocol::PacketReader;
    use crate::server::level::outbound_channel;
    use crate::server::tick::TickMetrics;
    use crate::world::{AntiXrayConfig, AntiXrayEngine, ChunkManager, SuperflatGenerator};

    #[tokio::test]
    async fn owned_cache_seams_stay_live_and_missing_chunks_are_not_loaded() {
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let mut cache = OwnedChunkReadCache::new(chunks.clone());
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        let west = BlockPos::new(-1, 90, 0);
        let east = BlockPos::new(16, 90, 0);
        let handle = chunks.get_or_load_chunk(west.chunk_pos()).await.unwrap();
        handle.write().unwrap().set_block(15, 90, 0, stone);
        assert_eq!(cache.get_block(west), stone);
        assert_eq!(cache.get_block(east), 0);
        assert!(!cache.is_loaded(east.chunk_pos()));
        assert_eq!(chunks.loaded_chunk_count_sync(), 1);
        chunks.get_or_load_chunk(east.chunk_pos()).await.unwrap();
        assert!(cache.is_loaded(east.chunk_pos()));
        // East and west share a slot. Neither handle may alias the other.
        for _ in 0..3 {
            assert_eq!(cache.get_block(west), stone);
            assert_eq!(cache.get_block(east), 0);
        }
        assert_eq!(cache.get_block(west), stone);
        handle.write().unwrap().set_block(15, 90, 0, 0);
        assert_eq!(cache.get_block(west), 0);
    }

    #[tokio::test]
    async fn block_change_pushes_light_update_and_reveals_hidden_ore() {
        let regs = GameRegistries::global();
        let stone = regs.block_state_id("minecraft:stone").unwrap();
        let ore = regs.block_state_id("minecraft:diamond_ore").unwrap();
        let torch = regs.block_state_id("minecraft:torch").unwrap();

        let engine = AntiXrayEngine::new(
            &AntiXrayConfig {
                enabled: true,
                ..Default::default()
            },
            DIM_OVERWORLD,
        );
        let chunks = Arc::new(
            ChunkManager::in_memory(Arc::new(SuperflatGenerator::default())).with_anti_xray(engine),
        );
        let (shutdown_tx, _) = watch::channel(false);
        let (mut level, _handle) = ServerLevel::new(
            Arc::clone(&chunks),
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(1)),
            shutdown_tx,
        );

        let (tx, mut rx) = outbound_channel();
        level.handle_player_join(1, Uuid::new_v4(), "tester".to_owned(), Vec::new(), 4, tx);
        while rx.try_recv().is_ok() {}

        // Torch above the floor and an ore buried inside the stone floor at (5, -50, 5)
        let torch_pos = BlockPos::new(0, -48, 0);
        let ore_pos = BlockPos::new(5, -50, 5);
        let cover_pos = BlockPos::new(5, -49, 5);
        level
            .set_world_block_in(DIM_OVERWORLD, torch_pos, torch)
            .await;
        level.set_world_block_in(DIM_OVERWORLD, ore_pos, ore).await;
        assert_eq!(
            level.get_world_block_in(DIM_OVERWORLD, cover_pos).await,
            stone
        );

        // Establish the client light baseline, then drop stale packets
        chunks.encode_chunk_cached(ChunkPos::ZERO).await.unwrap();
        while rx.try_recv().is_ok() {}

        // Removing the stone cover opens the buried ore and changes block light
        level.set_world_block_in(DIM_OVERWORLD, cover_pos, 0).await;

        let mut packets = Vec::new();
        while let Ok(pkt) = rx.try_recv() {
            packets.push(pkt);
        }

        let block_updates: Vec<(BlockPos, i32)> = packets
            .iter()
            .filter(|p| p.id == ids::PLAY_CB_BLOCK_UPDATE)
            .map(|p| {
                let mut r = PacketReader::new(&p.body);
                (r.read_block_pos().unwrap(), r.read_varint().unwrap())
            })
            .collect();
        assert!(block_updates.contains(&(cover_pos, 0)));
        assert!(
            block_updates.contains(&(ore_pos, ore as i32)),
            "buried ore must be revealed: {block_updates:?}"
        );
        assert!(
            packets.iter().any(|p| p.id == ids::PLAY_CB_LIGHT_UPDATE),
            "block light changed, a light update must be sent"
        );
    }
}
