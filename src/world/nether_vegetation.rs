#![allow(clippy::too_many_arguments)]
//! Exact Paper 26.3 Nether step 9 vegetation features (`weeping_vines`, `crimson_fungi`,
//! `crimson_forest_vegetation`) over a 3x3 chunk grid.

use crate::core::{BlockStateTable, ChunkPos, GameRegistries, Identifier};

use super::chunk::Chunk;
use super::noise::{WorldgenRandom, biome_manager_quart, obfuscate_seed_sha256};
use super::overworld_decor::DecoGrid;

fn st(name: &str) -> u32 {
    GameRegistries::global().block_state_id(name).unwrap_or(0)
}

fn biome_id(name: &str) -> u32 {
    let regs = GameRegistries::global();
    Identifier::parse(name)
        .ok()
        .and_then(|id| regs.biomes.id_of(&id))
        .unwrap_or(0)
}

#[inline]
fn next_inclusive(rng: &mut WorldgenRandom, lo: i32, hi: i32) -> i32 {
    if lo >= hi {
        lo
    } else {
        lo + rng.next_u32_bounded((hi - lo + 1) as u32) as i32
    }
}

#[inline]
fn sample_trapezoid_int(rng: &mut WorldgenRandom, min: i32, max: i32, plateau: i32) -> i32 {
    if plateau == 0 && max == -min {
        let b = (max + 1) as u32;
        return rng.next_u32_bounded(b) as i32 - rng.next_u32_bounded(b) as i32;
    }
    let range = max - min;
    if plateau >= range {
        return next_inclusive(rng, min, max);
    }
    let plateau_start = (range - plateau) / 2;
    let plateau_end = range - plateau_start;
    min + next_inclusive(rng, 0, plateau_end) + next_inclusive(rng, 0, plateau_start)
}

struct NetherGrid<'a> {
    dim: i32,
    min_cx: i32,
    min_cz: i32,
    min_y: i32,
    max_y: i32,
    zoom_seed: i64,
    grid: &'a mut [Chunk],
}

impl<'a> NetherGrid<'a> {
    fn new(seed: i64, center: ChunkPos, min_y: i32, height: i32, grid: &'a mut [Chunk]) -> Self {
        let dim = (grid.len() as f64).sqrt().round() as i32;
        let half = dim / 2;
        Self {
            dim,
            min_cx: center.x - half,
            min_cz: center.z - half,
            min_y,
            max_y: min_y + height - 1,
            zoom_seed: obfuscate_seed_sha256(seed),
            grid,
        }
    }

    #[inline]
    fn in_bounds(&self, wx: i32, wy: i32, wz: i32) -> bool {
        if wy < self.min_y || wy > self.max_y {
            return false;
        }
        let cx = wx.div_euclid(16) - self.min_cx;
        let cz = wz.div_euclid(16) - self.min_cz;
        (0..self.dim).contains(&cx) && (0..self.dim).contains(&cz)
    }

    #[inline]
    fn get(&self, wx: i32, wy: i32, wz: i32) -> u32 {
        if wy < self.min_y || wy > self.max_y {
            return 0;
        }
        let cx = wx.div_euclid(16) - self.min_cx;
        let cz = wz.div_euclid(16) - self.min_cz;
        if !(0..self.dim).contains(&cx) || !(0..self.dim).contains(&cz) {
            return 0;
        }
        self.grid[(cz * self.dim + cx) as usize].get_block(
            wx.rem_euclid(16) as usize,
            wy,
            wz.rem_euclid(16) as usize,
        )
    }

    #[inline]
    fn set(&mut self, wx: i32, wy: i32, wz: i32, state: u32) {
        if wy < self.min_y || wy > self.max_y {
            return;
        }
        let cx = wx.div_euclid(16) - self.min_cx;
        let cz = wz.div_euclid(16) - self.min_cz;
        if (0..self.dim).contains(&cx) && (0..self.dim).contains(&cz) {
            self.grid[(cz * self.dim + cx) as usize].set_block(
                wx.rem_euclid(16) as usize,
                wy,
                wz.rem_euclid(16) as usize,
                state,
            );
        }
    }

    #[inline]
    fn get_biome(&self, wx: i32, wy: i32, wz: i32) -> u32 {
        let (qx, qy, qz) = biome_manager_quart(self.zoom_seed, wx, wy, wz);
        let cx = ((qx >> 2) - self.min_cx).clamp(0, self.dim - 1);
        let cz = ((qz >> 2) - self.min_cz).clamp(0, self.dim - 1);
        let min_qy = self.min_y >> 2;
        let max_qy = self.max_y >> 2;
        let rel_qy = (qy.clamp(min_qy, max_qy) - min_qy) as usize;
        let sec_idx = rel_qy >> 2;
        self.grid[(cz * self.dim + cx) as usize].sections()[sec_idx].get_biome(
            (qx & 3) as usize,
            rel_qy & 3,
            (qz & 3) as usize,
        )
    }

    /// `Heightmap.Types.MOTION_BLOCKING` (`y + 1` of highest non-air block).
    fn motion_blocking_y(&self, wx: i32, wz: i32) -> i32 {
        for y in (self.min_y..=self.max_y).rev() {
            if self.get(wx, y, wz) != 0 {
                return y + 1;
            }
        }
        self.min_y
    }

    /// Exact Paper `CountOnEveryLayerPlacement.findOnGroundYPosition`.
    fn find_on_ground_y(
        &self,
        x: i32,
        start_y: i32,
        z: i32,
        target_layer: i32,
        bedrock: u32,
        lava: u32,
        water: u32,
    ) -> Option<i32> {
        let is_empty = |s: u32| s == 0 || s == lava || s == water;
        let mut current_layer = 0;
        let mut current_block = self.get(x, start_y, z);
        for y in (self.min_y + 1..=start_y).rev() {
            let below = self.get(x, y - 1, z);
            if !is_empty(below) && is_empty(current_block) && below != bedrock {
                if current_layer == target_layer {
                    return Some(y);
                }
                current_layer += 1;
            }
            current_block = below;
        }
        None
    }
}

struct NetherBlocks {
    bedrock: u32,
    lava: u32,
    water: u32,
    netherrack: u32,
    nether_wart_block: u32,
    crimson_nylium: u32,
    warped_nylium: u32,
    crimson_stem: u32,
    shroomlight: u32,
    crimson_roots: u32,
    crimson_fungus: u32,
    warped_fungus: u32,
    weeping_vines_plant: u32,
    weeping_vines_age: [u32; 26],
    soul_soil: u32,
    dirt: u32,
    basalt: u32,
    blackstone: u32,
    fire: u32,
    glowstone: u32,
    crimson_forest_biome: u32,
    nether_wastes_biome: u32,
    basalt_deltas_biome: u32,
    soul_sand_valley: u32,
    mushrooms: [u32; 2],
}

impl NetherBlocks {
    fn get() -> &'static Self {
        static CACHE: std::sync::OnceLock<NetherBlocks> = std::sync::OnceLock::new();
        CACHE.get_or_init(Self::load)
    }

    fn load() -> Self {
        let table = BlockStateTable::global();
        let default_wv = st("minecraft:weeping_vines");
        let mut weeping_vines_age = [default_wv; 26];
        for (age, slot) in weeping_vines_age.iter_mut().enumerate() {
            if let Some(id) = table.state_id(
                "minecraft:weeping_vines",
                &[("age".to_owned(), age.to_string())],
            ) {
                *slot = id;
            }
        }
        Self {
            bedrock: st("minecraft:bedrock"),
            lava: st("minecraft:lava"),
            water: st("minecraft:water"),
            netherrack: st("minecraft:netherrack"),
            nether_wart_block: st("minecraft:nether_wart_block"),
            crimson_nylium: st("minecraft:crimson_nylium"),
            warped_nylium: st("minecraft:warped_nylium"),
            crimson_stem: st("minecraft:crimson_stem"),
            shroomlight: st("minecraft:shroomlight"),
            crimson_roots: st("minecraft:crimson_roots"),
            crimson_fungus: st("minecraft:crimson_fungus"),
            warped_fungus: st("minecraft:warped_fungus"),
            weeping_vines_plant: st("minecraft:weeping_vines_plant"),
            weeping_vines_age,
            soul_soil: st("minecraft:soul_soil"),
            dirt: st("minecraft:dirt"),
            basalt: st("minecraft:basalt"),
            blackstone: st("minecraft:blackstone"),
            fire: st("minecraft:fire"),
            glowstone: st("minecraft:glowstone"),
            crimson_forest_biome: biome_id("minecraft:crimson_forest"),
            nether_wastes_biome: biome_id("minecraft:nether_wastes"),
            basalt_deltas_biome: biome_id("minecraft:basalt_deltas"),
            soul_sand_valley: biome_id("minecraft:soul_sand_valley"),
            mushrooms: [st("minecraft:brown_mushroom"), st("minecraft:red_mushroom")],
        }
    }

    #[inline]
    fn is_replaceable(&self, state: u32) -> bool {
        state == 0 || state == self.lava || state == self.water || state == self.crimson_roots
    }

    #[inline]
    fn can_fungus_replace_non_plant(&self, state: u32) -> bool {
        self.is_replaceable(state)
            || state == self.crimson_fungus
            || state == self.warped_fungus
            || state == self.weeping_vines_plant
            || self.weeping_vines_age.contains(&state)
    }

    #[inline]
    fn can_crimson_veg_survive_on(&self, below: u32) -> bool {
        below == self.crimson_nylium
            || below == self.warped_nylium
            || below == self.soul_soil
            || below == self.dirt
    }
}

/// Step 2, feature 0. A 5x5 standalone grid decorates the inner 3x3;
/// a 3x3 staged grid decorates its center only.
pub(super) fn apply_basalt_pillars(
    seed: i64,
    center: ChunkPos,
    min_y: i32,
    height: i32,
    grid: &mut [Chunk],
) {
    let b = NetherBlocks::get();
    if !super::overworld_decor::BiomeMask::from_grid(grid).contains(b.soul_sand_valley) {
        return;
    }
    let mut world = NetherGrid::new(seed, center, min_y, height, grid);
    let radius = world.dim / 2 - 1;
    for dz in -radius..=radius {
        for dx in -radius..=radius {
            let ox = (center.x + dx) * 16;
            let oz = (center.z + dz) * 16;
            let mut rng = WorldgenRandom::new_xoroshiro(0);
            let decoration = rng.set_decoration_seed(seed, ox, oz);
            rng.set_feature_seed(decoration, 0, 2);
            for _ in 0..10 {
                let x = ox + rng.next_u32_bounded(16) as i32;
                let z = oz + rng.next_u32_bounded(16) as i32;
                let y = next_inclusive(&mut rng, min_y, min_y + height - 1);
                if DecoGrid::is_air_state(world.get(x, y, z))
                    && !DecoGrid::is_air_state(world.get(x, y + 1, z))
                    && world.get_biome(x, y, z) == b.soul_sand_valley
                {
                    place_basalt_pillar(&mut world, &mut rng, b.basalt, x, y, z);
                }
            }
        }
    }
}

fn place_basalt_pillar(
    world: &mut NetherGrid<'_>,
    rng: &mut WorldgenRandom,
    basalt: u32,
    x: i32,
    y: i32,
    z: i32,
) {
    const SIDES: [(i32, i32); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];
    // SingleBlockPillar consumes a continuation draw even at probability 1.
    let column = |world: &mut NetherGrid<'_>, rng: &mut WorldgenRandom, x, z, chance| {
        let mut bottom = y;
        while DecoGrid::is_air_state(world.get(x, bottom, z))
            && rng.next_f32() < chance
            && bottom >= world.min_y
        {
            world.set(x, bottom, z, basalt);
            bottom -= 1;
        }
        bottom + 1
    };
    let cap = column(world, rng, x, z, 1.0);
    // The cap's projected patch starts one block below the last pillar block.
    for dx in -3i32..=3 {
        for dz in -3i32..=3 {
            if rng.next_u32_bounded(10) as i32 >= 10 - (dx * dz).abs() {
                continue;
            }
            let mut py = cap - 1;
            while py > cap - 4 && DecoGrid::is_air_state(world.get(x + dx, py - 1, z + dz)) {
                py -= 1;
            }
            if !DecoGrid::is_air_state(world.get(x + dx, py - 1, z + dz)) {
                world.set(x + dx, py, z + dz, basalt);
            }
        }
    }
    for (dx, dz) in SIDES {
        if rng.next_f32() < 0.5 {
            world.set(x + dx, cap, z + dz, basalt);
        }
    }
    for (dx, dz) in SIDES {
        column(world, rng, x + dx, z + dz, 0.9);
    }
}

/// Applies Nether step 7 (`patch_fire`, `glowstone_extra`, `glowstone`) and step 9
/// Crimson Forest vegetation (`weeping_vines`, `crimson_fungi`, `crimson_forest_vegetation`)
/// across a 3x3 chunk grid centered on `center_pos`.
pub fn apply_nether_vegetation(
    seed: i64,
    center_pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid: &mut [Chunk],
) {
    apply_nether_vegetation_with_radius(seed, center_pos, min_y, height, grid, 1);
}

/// Applies Nether step 7/9 vegetation for ONLY the center chunk `pos` inside a 3×3 grid.
pub fn apply_nether_vegetation_single_chunk(
    seed: i64,
    pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid_3x3: &mut [Chunk],
) {
    apply_nether_vegetation_with_radius(seed, pos, min_y, height, grid_3x3, 0);
}

fn apply_nether_vegetation_with_radius(
    seed: i64,
    center_pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid: &mut [Chunk],
    decor_radius: i32,
) {
    let b = NetherBlocks::get();
    let present = super::overworld_decor::BiomeMask::from_grid(grid);
    let mut world = NetherGrid::new(seed, center_pos, min_y, height, grid);

    let warped = biome_id("minecraft:warped_forest");
    let has_crimson = present.contains(b.crimson_forest_biome);
    let has_fire_biome = has_crimson || present.contains(b.nether_wastes_biome);

    for dz in -decor_radius..=decor_radius {
        for dx in -decor_radius..=decor_radius {
            let cx = center_pos.x + dx;
            let cz = center_pos.z + dz;
            let origin_x = cx * 16;
            let origin_z = cz * 16;
            let mut rng = WorldgenRandom::new_xoroshiro(0);
            let dec_seed = rng.set_decoration_seed(seed, origin_x, origin_z);

            // Step 7, index 4: minecraft:patch_fire
            if has_fire_biome {
                rng.set_feature_seed(dec_seed, 4, 7);
                let count = next_inclusive(&mut rng, 0, 5);
                for _ in 0..count {
                    let ox = origin_x + rng.next_u32_bounded(16) as i32;
                    let oz = origin_z + rng.next_u32_bounded(16) as i32;
                    let oy = next_inclusive(&mut rng, min_y + 4, min_y + height - 1 - 4);
                    let bid = world.get_biome(ox, oy, oz);
                    if bid == b.nether_wastes_biome || bid == b.crimson_forest_biome {
                        for _ in 0..96 {
                            let px = ox + sample_trapezoid_int(&mut rng, -7, 7, 0);
                            let py = oy + sample_trapezoid_int(&mut rng, -3, 3, 0);
                            let pz = oz + sample_trapezoid_int(&mut rng, -7, 7, 0);
                            if world.in_bounds(px, py, pz)
                                && world.get(px, py, pz) == 0
                                && world.get(px, py - 1, pz) == b.netherrack
                            {
                                world.set(px, py, pz, b.fire);
                            }
                        }
                    }
                }
            }

            // Step 7, index 6: minecraft:glowstone_extra
            rng.set_feature_seed(dec_seed, 6, 7);
            let gs_count = {
                let bound = rng.next_u32_bounded(10) + 1;
                rng.next_u32_bounded(bound) as i32
            };
            for _ in 0..gs_count {
                let ox = origin_x + rng.next_u32_bounded(16) as i32;
                let oz = origin_z + rng.next_u32_bounded(16) as i32;
                let oy = next_inclusive(&mut rng, min_y + 4, min_y + height - 1 - 4);
                let above = world.get(ox, oy + 1, oz);
                if world.get(ox, oy, oz) == 0
                    && (above == b.netherrack || above == b.basalt || above == b.blackstone)
                {
                    place_glowstone_cluster(&mut world, &mut rng, b, ox, oy, oz);
                }
            }

            // Step 7, index 7: minecraft:glowstone
            rng.set_feature_seed(dec_seed, 7, 7);
            for _ in 0..10 {
                let ox = origin_x + rng.next_u32_bounded(16) as i32;
                let oz = origin_z + rng.next_u32_bounded(16) as i32;
                let oy = next_inclusive(&mut rng, min_y, min_y + height - 1);
                let above = world.get(ox, oy + 1, oz);
                if world.get(ox, oy, oz) == 0
                    && (above == b.netherrack || above == b.basalt || above == b.blackstone)
                {
                    place_glowstone_cluster(&mut world, &mut rng, b, ox, oy, oz);
                }
            }

            // Nether step 7 indices 9 and 10. The biome filter runs once
            // before the 96 offsets, including offsets into adjacent chunks.
            for (index, mushroom) in b.mushrooms.into_iter().enumerate() {
                rng.set_feature_seed(dec_seed, 9 + index as i32, 7);
                if rng.next_f32() >= 0.5 {
                    continue;
                }
                let ox = origin_x + rng.next_u32_bounded(16) as i32;
                let oz = origin_z + rng.next_u32_bounded(16) as i32;
                let oy = next_inclusive(&mut rng, min_y, min_y + height - 1);
                let biome = world.get_biome(ox, oy, oz);
                if biome != b.nether_wastes_biome && biome != b.basalt_deltas_biome {
                    continue;
                }
                let light = super::light::BlockLightTable::global();
                for _ in 0..96 {
                    let x = ox + sample_trapezoid_int(&mut rng, -7, 7, 0);
                    let y = oy + sample_trapezoid_int(&mut rng, -3, 3, 0);
                    let z = oz + sample_trapezoid_int(&mut rng, -7, 7, 0);
                    if DecoGrid::is_air_state(world.get(x, y, z))
                        && light.is_solid_render(world.get(x, y - 1, z))
                    {
                        world.set(x, y, z, mushroom);
                    }
                }
            }

            if !has_crimson && !present.contains(warped) {
                continue;
            }

            // Step 9, index 7: minecraft:weeping_vines
            rng.set_feature_seed(dec_seed, 7, 9);
            for _ in 0..10 {
                let ox = origin_x + rng.next_u32_bounded(16) as i32;
                let oz = origin_z + rng.next_u32_bounded(16) as i32;
                let oy = next_inclusive(&mut rng, min_y, min_y + height - 1);
                if world.get_biome(ox, oy, oz) != b.crimson_forest_biome {
                    continue;
                }
                let above = world.get(ox, oy + 1, oz);
                if world.get(ox, oy, oz) == 0
                    && (above == b.netherrack || above == b.nether_wart_block)
                {
                    place_weeping_vines_overlay(&mut world, &mut rng, b, ox, oy, oz);
                }
            }

            // Step 9, index 8: minecraft:crimson_fungi (CountOnEveryLayer(8) -> Biome -> HugeFungus)
            // Exact Paper FeaturePlacer: CountOnEveryLayer collects ALL positions across ALL layers
            // BEFORE running subsequent modifiers / HugeFungusFeature.place!
            rng.set_feature_seed(dec_seed, 8, 9);
            let mut fungi_positions = Vec::new();
            let mut layer = 0;
            loop {
                let mut found_any = false;
                for _ in 0..8 {
                    let x = origin_x + rng.next_u32_bounded(16) as i32;
                    let z = origin_z + rng.next_u32_bounded(16) as i32;
                    let start_y = world.motion_blocking_y(x, z);
                    if let Some(y) =
                        world.find_on_ground_y(x, start_y, z, layer, b.bedrock, b.lava, b.water)
                    {
                        found_any = true;
                        fungi_positions.push((x, y, z));
                    }
                }
                layer += 1;
                if !found_any {
                    break;
                }
            }
            for (x, y, z) in fungi_positions {
                let biome = world.get_biome(x, y, z);
                if biome == b.crimson_forest_biome || biome == warped {
                    place_huge_fungus(&mut world, &mut rng, b, x, y, z, height);
                }
            }

            // Step 9, index 9: minecraft:crimson_forest_vegetation
            rng.set_feature_seed(dec_seed, 9, 9);
            let mut veg_positions = Vec::new();
            let mut layer = 0;
            loop {
                let mut found_any = false;
                for _ in 0..6 {
                    let x = origin_x + rng.next_u32_bounded(16) as i32;
                    let z = origin_z + rng.next_u32_bounded(16) as i32;
                    let start_y = world.motion_blocking_y(x, z);
                    if let Some(y) =
                        world.find_on_ground_y(x, start_y, z, layer, b.bedrock, b.lava, b.water)
                    {
                        found_any = true;
                        veg_positions.push((x, y, z));
                    }
                }
                layer += 1;
                if !found_any {
                    break;
                }
            }
            for (x, y, z) in veg_positions {
                if world.get_biome(x, y, z) != b.crimson_forest_biome {
                    continue;
                }
                let below = world.get(x, y - 1, z);
                if below != b.crimson_nylium && below != b.warped_nylium {
                    continue;
                }
                for _ in 0..64 {
                    let ox = x + sample_trapezoid_int(&mut rng, -7, 7, 0);
                    let oy = y + sample_trapezoid_int(&mut rng, -3, 3, 0);
                    let oz = z + sample_trapezoid_int(&mut rng, -7, 7, 0);
                    if world.in_bounds(ox, oy, oz) && world.get(ox, oy, oz) == 0 {
                        let roll = rng.next_u32_bounded(99);
                        let chosen = if roll < 87 {
                            b.crimson_roots
                        } else if roll < 98 {
                            b.crimson_fungus
                        } else {
                            b.warped_fungus
                        };
                        let under = world.get(ox, oy - 1, oz);
                        if b.can_crimson_veg_survive_on(under) {
                            world.set(ox, oy, oz, chosen);
                        }
                    }
                }
            }
        }
    }
}

fn place_glowstone_cluster(
    world: &mut NetherGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &NetherBlocks,
    ox: i32,
    oy: i32,
    oz: i32,
) {
    world.set(ox, oy, oz, b.glowstone);
    const DIRS: [(i32, i32, i32); 6] = [
        (0, -1, 0),
        (0, 1, 0),
        (0, 0, -1),
        (0, 0, 1),
        (-1, 0, 0),
        (1, 0, 0),
    ];
    for _ in 0..1500 {
        let px = ox + sample_trapezoid_int(rng, -7, 7, 0);
        let py = oy + next_inclusive(rng, -11, 0);
        let pz = oz + sample_trapezoid_int(rng, -7, 7, 0);
        if world.in_bounds(px, py, pz) && world.get(px, py, pz) == 0 {
            let mut n = 0;
            for &(dx, dy, dz) in &DIRS {
                if world.get(px + dx, py + dy, pz + dz) == b.glowstone {
                    n += 1;
                    if n > 1 {
                        break;
                    }
                }
            }
            if n == 1 {
                world.set(px, py, pz, b.glowstone);
            }
        }
    }
}

fn place_weeping_vines_overlay(
    world: &mut NetherGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &NetherBlocks,
    ox: i32,
    oy: i32,
    oz: i32,
) {
    // Part 1: random_neighbor_spread (nether_wart_block, attempts=200)
    world.set(ox, oy, oz, b.nether_wart_block);
    const DIRS: [(i32, i32, i32); 6] = [
        (0, -1, 0),
        (0, 1, 0),
        (0, 0, -1),
        (0, 0, 1),
        (-1, 0, 0),
        (1, 0, 0),
    ];
    for _ in 0..200 {
        let px = ox + sample_trapezoid_int(rng, -5, 5, 0);
        let py = oy + sample_trapezoid_int(rng, -4, 1, 3);
        let pz = oz + sample_trapezoid_int(rng, -5, 5, 0);
        if world.in_bounds(px, py, pz) && world.get(px, py, pz) == 0 {
            let mut n = 0;
            for &(dx, dy, dz) in &DIRS {
                let s = world.get(px + dx, py + dy, pz + dz);
                if s == b.netherrack || s == b.nether_wart_block {
                    n += 1;
                    if n > 1 {
                        break;
                    }
                }
            }
            if n == 1 {
                world.set(px, py, pz, b.nether_wart_block);
            }
        }
    }

    // Part 2: count(100) -> offset -> air & above in [netherrack, nether_wart_block] -> block_column(down)
    for _ in 0..100 {
        let px = ox + sample_trapezoid_int(rng, -7, 7, 0);
        let py = oy + sample_trapezoid_int(rng, -4, 1, 3);
        let pz = oz + sample_trapezoid_int(rng, -7, 7, 0);
        if !world.in_bounds(px, py, pz) || world.get(px, py, pz) != 0 {
            continue;
        }
        let above = world.get(px, py + 1, pz);
        if above != b.netherrack && above != b.nether_wart_block {
            continue;
        }
        // Layer 0 weighted_list: [uniform(1..8):10, uniform(2..17):2, const(1):3] (total=15)
        let w = rng.next_u32_bounded(15);
        let mut h0 = if w < 10 {
            next_inclusive(rng, 1, 8)
        } else if w < 12 {
            next_inclusive(rng, 2, 17)
        } else {
            1
        };
        let mut h1 = 1i32;
        let total = h0 + h1;
        // Check air below (BlockColumnFeature checks nextPos = placePos.move(DOWN) for y in 0..total)
        let mut avail = total;
        for step in 0..total {
            if world.get(px, py - 1 - step, pz) != 0 {
                avail = step;
                break;
            }
        }
        // prioritize_tip = true: truncate from layer 0 first, then layer 1
        let mut to_remove = total - avail;
        let rem0 = h0.min(to_remove);
        h0 -= rem0;
        to_remove -= rem0;
        let rem1 = h1.min(to_remove);
        h1 -= rem1;

        let mut cy = py;
        for _ in 0..h0 {
            world.set(px, cy, pz, b.weeping_vines_plant);
            cy -= 1;
        }
        for _ in 0..h1 {
            let age = next_inclusive(rng, 17, 25) as usize;
            world.set(px, cy, pz, b.weeping_vines_age[age]);
            cy -= 1;
        }
    }
}

fn try_place_hat_vines(
    world: &mut NetherGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &NetherBlocks,
    x: i32,
    y: i32,
    z: i32,
) {
    let py = y - 1;
    if world.get(x, py, z) != 0 {
        return;
    }
    let mut goal = next_inclusive(rng, 1, 5);
    if rng.next_u32_bounded(7) == 0 {
        goal *= 2;
    }
    for h in 0..=goal {
        let cy = py - h;
        if world.get(x, cy, z) == 0 {
            if h == goal || world.get(x, cy - 1, z) != 0 {
                let age = next_inclusive(rng, 23, 25) as usize;
                world.set(x, cy, z, b.weeping_vines_age[age]);
                break;
            }
            world.set(x, cy, z, b.weeping_vines_plant);
        }
    }
}

fn place_huge_fungus(
    world: &mut NetherGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &NetherBlocks,
    ox: i32,
    oy: i32,
    oz: i32,
    gen_depth: i32,
) {
    let warped = world.get_biome(ox, oy, oz) == biome_id("minecraft:warped_forest");
    let (soil, stem, hat) = if warped {
        (
            b.warped_nylium,
            st("minecraft:warped_stem"),
            st("minecraft:warped_wart_block"),
        )
    } else {
        (b.crimson_nylium, b.crimson_stem, b.nether_wart_block)
    };
    if world.get(ox, oy - 1, oz) != soil {
        return;
    }
    let mut total_height = next_inclusive(rng, 4, 13);
    if rng.next_u32_bounded(12) == 0 {
        total_height *= 2;
    }
    if oy + total_height + 1 >= gen_depth {
        return;
    }
    let is_huge = rng.next_f32() < 0.06;
    world.set(ox, oy, oz, 0);

    // Stem
    let stem_rad: i32 = if is_huge { 1 } else { 0 };
    for dx in -stem_rad..=stem_rad {
        for dz in -stem_rad..=stem_rad {
            let corner = is_huge && dx.abs() == stem_rad && dz.abs() == stem_rad;
            for dy in 0..total_height {
                let px = ox + dx;
                let py = oy + dy;
                let pz = oz + dz;
                if b.can_fungus_replace_non_plant(world.get(px, py, pz)) {
                    if corner {
                        if rng.next_f32() < 0.1 {
                            world.set(px, py, pz, stem);
                        }
                    } else {
                        world.set(px, py, pz, stem);
                    }
                }
            }
        }
    }

    // Hat
    let hat_height =
        (rng.next_u32_bounded((1 + total_height / 3) as u32) as i32 + 5).min(total_height);
    let hat_start_y = total_height - hat_height;
    for dy in hat_start_y..=total_height {
        let mut radius = if dy < total_height - rng.next_u32_bounded(3) as i32 {
            2
        } else {
            1
        };
        if hat_height > 8 && dy < hat_start_y + 4 {
            radius = 3;
        }
        if is_huge {
            radius += 1;
        }
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                let edge_x = dx == -radius || dx == radius;
                let edge_z = dz == -radius || dz == radius;
                let inside = !edge_x && !edge_z && dy != total_height;
                let corner = edge_x && edge_z;
                let is_hat_bottom = dy < hat_start_y + 3;
                let px = ox + dx;
                let py = oy + dy;
                let pz = oz + dz;
                if !b.is_replaceable(world.get(px, py, pz)) {
                    continue;
                }
                if is_hat_bottom {
                    if !inside {
                        if world.get(px, py - 1, pz) == hat {
                            world.set(px, py, pz, hat);
                        } else if rng.next_f32() < 0.15 {
                            world.set(px, py, pz, hat);
                            if !warped && rng.next_u32_bounded(11) == 0 {
                                try_place_hat_vines(world, rng, b, px, py, pz);
                            }
                        }
                    }
                } else {
                    let (decor_p, hat_p, vine_p) = if inside {
                        (0.1_f32, 0.2_f32, 0.1_f32)
                    } else if corner {
                        (0.01_f32, 0.7_f32, 0.083_f32)
                    } else {
                        (5.0e-4_f32, 0.98_f32, 0.07_f32)
                    };
                    if rng.next_f32() < decor_p {
                        world.set(px, py, pz, b.shroomlight);
                    } else if rng.next_f32() < hat_p {
                        world.set(px, py, pz, hat);
                        if !warped && rng.next_f32() < vine_p {
                            try_place_hat_vines(world, rng, b, px, py, pz);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warped_forest_without_crimson_neighbors_grows_stems_and_caps() {
        let mut grid = Vec::new();
        for z in -1..=1 {
            for x in -1..=1 {
                let mut chunk = Chunk::new_empty(ChunkPos::new(x, z), 0, 8);
                for section in chunk.sections_mut() {
                    section.set_uniform_biome(biome_id("minecraft:warped_forest"));
                }
                let soil = st("minecraft:warped_nylium");
                for i in 0..16 {
                    for j in 0..16 {
                        chunk.set_block(i, 32, j, soil);
                    }
                }
                grid.push(chunk);
            }
        }
        apply_nether_vegetation_single_chunk(42, ChunkPos::new(0, 0), 0, 128, &mut grid);
        let contains = |state| {
            (33..64).any(|y| (0..16).any(|x| (0..16).any(|z| grid[4].get_block(x, y, z) == state)))
        };
        assert!(contains(st("minecraft:warped_stem")));
        assert!(contains(st("minecraft:warped_wart_block")));
        assert!(!contains(st("minecraft:crimson_stem")));
    }
}
