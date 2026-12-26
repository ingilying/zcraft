#![allow(clippy::too_many_arguments, clippy::needless_range_loop)]
//! Exact Paper 26.3 Overworld step 9 (`VEGETAL_DECORATION`) features over a 3x3 chunk grid.
//!
//! Currently implements:
//! - Lush Caves: `lush_caves_ceiling_vegetation` (idx 30), `cave_vines` (idx 31),
//!   `lush_caves_clay` (idx 32), `lush_caves_vegetation` (idx 33), `spore_blossom` (idx 35).

use std::borrow::Cow;
use std::sync::OnceLock;

use crate::core::{BlockStateTable, ChunkPos, GameRegistries, Identifier, TagRegistry};

use super::chunk::Chunk;
use super::noise::{WorldgenRandom, biome_manager_quart, obfuscate_seed_sha256};
use super::overworld_decor::{BiomeMask, DecoGrid, OverworldDecorPack};

fn st(name: &str) -> u32 {
    GameRegistries::global().block_state_id(name).unwrap_or(0)
}

fn st_props(name: &str, props: &[(&str, &str)]) -> u32 {
    let owned: Vec<(String, String)> = props
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    BlockStateTable::global()
        .state_id(name, &owned)
        .unwrap_or_else(|| st(name))
}

fn biome_id(name: &str) -> u32 {
    let regs = GameRegistries::global();
    Identifier::parse(name)
        .ok()
        .and_then(|id| regs.biomes.id_of(&id))
        .unwrap_or(0)
}

fn load_wildflowers() -> [u32; 16] {
    let mut states = [0u32; 16];
    // `feature/wildflower.json` weighted list order: plain default state (`facing=north`,
    // `flower_amount=1`), amount 1 east/south/west, then amounts 2..=4 north/east/south/west.
    states[0] = st("minecraft:wildflowers");
    let mut idx = 1usize;
    for facing in ["east", "south", "west"] {
        states[idx] = st_props(
            "minecraft:wildflowers",
            &[("facing", facing), ("flower_amount", "1")],
        );
        idx += 1;
    }
    for amount in ["2", "3", "4"] {
        for facing in ["north", "east", "south", "west"] {
            states[idx] = st_props(
                "minecraft:wildflowers",
                &[("facing", facing), ("flower_amount", amount)],
            );
            idx += 1;
        }
    }
    states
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
fn sample_trapezoid(rng: &mut WorldgenRandom, min: i32, max: i32, plateau: i32) -> i32 {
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

/// Exact replica of Java `HashSet<BlockPos>` iteration order (JDK `HashMap` table layout,
/// `Vec3i.hashCode() = (y + z * 31) * 31 + x`, `spread(h) = h ^ (h >>> 16)`).
pub(super) struct JavaBlockPosSet {
    buckets: Vec<Vec<(i32, i32, i32)>>,
    len: usize,
    threshold: usize,
}

impl JavaBlockPosSet {
    pub(super) fn new() -> Self {
        Self {
            buckets: Vec::new(),
            len: 0,
            threshold: 0,
        }
    }

    #[inline]
    fn hash_pos(x: i32, y: i32, z: i32) -> usize {
        let h = y
            .wrapping_add(z.wrapping_mul(31))
            .wrapping_mul(31)
            .wrapping_add(x) as u32;
        (h ^ (h >> 16)) as usize
    }

    fn resize(&mut self) {
        let old_cap = self.buckets.len();
        let new_cap = if old_cap == 0 { 16 } else { old_cap * 2 };
        let new_threshold = (new_cap * 3) / 4;
        let mut new_buckets = vec![Vec::new(); new_cap];
        if old_cap > 0 {
            for (j, bucket) in self.buckets.drain(..).enumerate() {
                for pos in bucket {
                    let h = Self::hash_pos(pos.0, pos.1, pos.2);
                    if (h & old_cap) == 0 {
                        new_buckets[j].push(pos);
                    } else {
                        new_buckets[j + old_cap].push(pos);
                    }
                }
            }
        }
        self.buckets = new_buckets;
        self.threshold = new_threshold;
    }

    pub(super) fn insert(&mut self, pos: (i32, i32, i32)) {
        if self.buckets.is_empty() {
            self.resize();
        }
        let idx = Self::hash_pos(pos.0, pos.1, pos.2) & (self.buckets.len() - 1);
        if self.buckets[idx].contains(&pos) {
            return;
        }
        self.buckets[idx].push(pos);
        self.len += 1;
        if self.len > self.threshold {
            self.resize();
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (i32, i32, i32)> + '_ {
        self.buckets.iter().flat_map(|b| b.iter().copied())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub(super) fn contains(&self, pos: (i32, i32, i32)) -> bool {
        !self.buckets.is_empty()
            && self.buckets[Self::hash_pos(pos.0, pos.1, pos.2) & (self.buckets.len() - 1)]
                .contains(&pos)
    }

    /// Removes and returns the first element in `java.util.HashSet` bucket iteration order.
    pub(super) fn pop_first(&mut self) -> Option<(i32, i32, i32)> {
        if self.len == 0 {
            return None;
        }
        for b in &mut self.buckets {
            if !b.is_empty() {
                self.len -= 1;
                return Some(b.remove(0));
            }
        }
        None
    }
}

/// Exact insertion-only `java.util.HashSet<BlockPos>` iteration order, including
/// HashMap treeification / red-black balancing when a bucket exceeds the JDK
/// thresholds. Needed because feature RNG is consumed in HashSet iteration order.
pub(super) fn java_hashset_iter_order(points: &[(i32, i32, i32)]) -> Vec<(i32, i32, i32)> {
    const NONE: usize = usize::MAX;
    struct Node {
        pos: (i32, i32, i32),
        hash: u32,
        next: usize,
        prev: usize,
        parent: usize,
        left: usize,
        right: usize,
        red: bool,
        tree: bool,
    }
    struct Sim {
        cap: usize,
        threshold: usize,
        len: usize,
        buckets: Vec<usize>,
        nodes: Vec<Node>,
    }
    fn spread(pos: (i32, i32, i32)) -> u32 {
        let h = pos
            .1
            .wrapping_add(pos.2.wrapping_mul(31))
            .wrapping_mul(31)
            .wrapping_add(pos.0) as u32;
        h ^ (h >> 16)
    }
    fn cmp_key(h1: u32, p1: (i32, i32, i32), h2: u32, p2: (i32, i32, i32)) -> i32 {
        // `dir` for inserting new key (h2, p2) relative to existing node (h1, p1):
        // hash first, then BlockPos.compareTo (y, z, x).
        if h1 > h2 {
            -1
        } else if h1 < h2 {
            1
        } else if p2.1 != p1.1 {
            if p2.1 < p1.1 { -1 } else { 1 }
        } else if p2.2 != p1.2 {
            if p2.2 < p1.2 { -1 } else { 1 }
        } else if p2.0 != p1.0 {
            if p2.0 < p1.0 { -1 } else { 1 }
        } else {
            0
        }
    }
    impl Sim {
        fn new() -> Self {
            Self {
                cap: 0,
                threshold: 0,
                len: 0,
                buckets: Vec::new(),
                nodes: Vec::new(),
            }
        }
        fn new_node(&mut self, pos: (i32, i32, i32), hash: u32, tree: bool) -> usize {
            let i = self.nodes.len();
            self.nodes.push(Node {
                pos,
                hash,
                next: NONE,
                prev: NONE,
                parent: NONE,
                left: NONE,
                right: NONE,
                red: false,
                tree,
            });
            i
        }
        fn rotate_left(&mut self, root: usize, p: usize) -> usize {
            let mut root = root;
            let r = self.nodes[p].right;
            if p == NONE || r == NONE {
                return root;
            }
            let rl = self.nodes[r].left;
            self.nodes[p].right = rl;
            if rl != NONE {
                self.nodes[rl].parent = p;
            }
            let pp = self.nodes[p].parent;
            self.nodes[r].parent = pp;
            if pp == NONE {
                root = r;
                self.nodes[r].red = false;
            } else if self.nodes[pp].left == p {
                self.nodes[pp].left = r;
            } else {
                self.nodes[pp].right = r;
            }
            self.nodes[r].left = p;
            self.nodes[p].parent = r;
            root
        }
        fn rotate_right(&mut self, root: usize, p: usize) -> usize {
            let mut root = root;
            let l = self.nodes[p].left;
            if p == NONE || l == NONE {
                return root;
            }
            let lr = self.nodes[l].right;
            self.nodes[p].left = lr;
            if lr != NONE {
                self.nodes[lr].parent = p;
            }
            let pp = self.nodes[p].parent;
            self.nodes[l].parent = pp;
            if pp == NONE {
                root = l;
                self.nodes[l].red = false;
            } else if self.nodes[pp].right == p {
                self.nodes[pp].right = l;
            } else {
                self.nodes[pp].left = l;
            }
            self.nodes[l].right = p;
            self.nodes[p].parent = l;
            root
        }
        fn balance_insertion(&mut self, root: usize, x: usize) -> usize {
            let mut root = root;
            let mut x = x;
            self.nodes[x].red = true;
            loop {
                let xp = self.nodes[x].parent;
                if xp == NONE {
                    self.nodes[x].red = false;
                    return x;
                }
                let xpp = self.nodes[xp].parent;
                if !self.nodes[xp].red || xpp == NONE {
                    return root;
                }
                let xppl = self.nodes[xpp].left;
                if xp == xppl {
                    let xppr = self.nodes[xpp].right;
                    if xppr != NONE && self.nodes[xppr].red {
                        self.nodes[xppr].red = false;
                        self.nodes[xp].red = false;
                        self.nodes[xpp].red = true;
                        x = xpp;
                    } else {
                        let mut xp_v = xp;
                        let mut xpp_v = xpp;
                        if x == self.nodes[xp_v].right {
                            x = xp_v;
                            root = self.rotate_left(root, xp_v);
                            let new_xp = self.nodes[x].parent;
                            xp_v = new_xp;
                            xpp_v = if new_xp == NONE {
                                NONE
                            } else {
                                self.nodes[new_xp].parent
                            };
                        }
                        if xp_v != NONE {
                            self.nodes[xp_v].red = false;
                            if xpp_v != NONE {
                                self.nodes[xpp_v].red = true;
                                root = self.rotate_right(root, xpp_v);
                            }
                        }
                    }
                } else {
                    let xpp_l = self.nodes[xpp].left;
                    if xpp_l != NONE && self.nodes[xpp_l].red {
                        self.nodes[xpp_l].red = false;
                        self.nodes[xp].red = false;
                        self.nodes[xpp].red = true;
                        x = xpp;
                    } else {
                        let mut xp_v = xp;
                        let mut xpp_v = xpp;
                        if x == self.nodes[xp_v].left {
                            x = xp_v;
                            root = self.rotate_right(root, xp_v);
                            let new_xp = self.nodes[x].parent;
                            xp_v = new_xp;
                            xpp_v = if new_xp == NONE {
                                NONE
                            } else {
                                self.nodes[new_xp].parent
                            };
                        }
                        if xp_v != NONE {
                            self.nodes[xp_v].red = false;
                            if xpp_v != NONE {
                                self.nodes[xpp_v].red = true;
                                root = self.rotate_left(root, xpp_v);
                            }
                        }
                    }
                }
            }
        }
        fn move_root_to_front(&mut self, index: usize, root: usize) {
            if root == NONE {
                return;
            }
            let first = self.buckets[index];
            if root == first {
                return;
            }
            self.buckets[index] = root;
            let rp = self.nodes[root].prev;
            let rn = self.nodes[root].next;
            if rn != NONE {
                self.nodes[rn].prev = rp;
            }
            if rp != NONE {
                self.nodes[rp].next = rn;
            }
            if first != NONE {
                self.nodes[first].prev = root;
            }
            self.nodes[root].next = first;
            self.nodes[root].prev = NONE;
        }
        fn treeify_bucket_at(&mut self, _index: usize, head: usize) {
            let mut root = NONE;
            let mut x = head;
            while x != NONE {
                let next = self.nodes[x].next;
                self.nodes[x].tree = true;
                self.nodes[x].left = NONE;
                self.nodes[x].right = NONE;
                if root == NONE {
                    self.nodes[x].parent = NONE;
                    self.nodes[x].red = false;
                    root = x;
                } else {
                    let h = self.nodes[x].hash;
                    let pos = self.nodes[x].pos;
                    let mut p = root;
                    loop {
                        let dir = cmp_key(self.nodes[p].hash, self.nodes[p].pos, h, pos);
                        let xp = p;
                        let next_p = if dir <= 0 {
                            self.nodes[p].left
                        } else {
                            self.nodes[p].right
                        };
                        if next_p == NONE {
                            self.nodes[x].parent = xp;
                            if dir <= 0 {
                                self.nodes[xp].left = x;
                            } else {
                                self.nodes[xp].right = x;
                            }
                            root = self.balance_insertion(root, x);
                            break;
                        }
                        p = next_p;
                    }
                }
                x = next;
            }
            let idx = (self.cap - 1) & (self.nodes[root].hash as usize);
            self.move_root_to_front(idx, root);
        }
        fn treeify_bin(&mut self, index: usize, _hash: u32) {
            if self.cap < 64 {
                self.resize();
                return;
            }
            let head = self.buckets[index];
            if head != NONE {
                self.treeify_bucket_at(index, head);
            }
        }
        fn split_tree(&mut self, start: usize, old_index: usize, bit: usize) {
            let mut lo = Vec::new();
            let mut hi = Vec::new();
            let mut e = start;
            while e != NONE {
                let next = self.nodes[e].next;
                if (self.nodes[e].hash as usize & bit) == 0 {
                    lo.push(e);
                } else {
                    hi.push(e);
                }
                e = next;
            }
            for (list, idx) in [(lo, old_index), (hi, old_index + bit)] {
                if list.is_empty() {
                    continue;
                }
                let mut prev = NONE;
                for &n in &list {
                    self.nodes[n].prev = prev;
                    if prev != NONE {
                        self.nodes[prev].next = n;
                    }
                    prev = n;
                }
                self.nodes[prev].next = NONE;
                let head = list[0];
                let count = list.len();
                self.buckets[idx] = head;
                if count <= 6 {
                    for &n in &list {
                        self.nodes[n].tree = false;
                        self.nodes[n].left = NONE;
                        self.nodes[n].right = NONE;
                        self.nodes[n].parent = NONE;
                    }
                } else {
                    self.treeify_bucket_at(idx, head);
                }
            }
        }
        fn resize(&mut self) {
            let old_buckets = std::mem::take(&mut self.buckets);
            let old_cap = old_buckets.len();
            let old_thr = self.threshold;
            let (new_cap, mut new_thr) = if old_cap > 0 {
                let nc = old_cap * 2;
                let nt = if old_cap >= 16 { old_thr * 2 } else { 0 };
                (nc, nt)
            } else if old_thr > 0 {
                (old_thr, 0)
            } else {
                (16, 12)
            };
            if new_thr == 0 {
                new_thr = ((new_cap as f32 * 0.75) as usize).max(1);
            }
            self.cap = new_cap;
            self.threshold = new_thr;
            self.buckets = vec![NONE; new_cap];
            if old_cap == 0 {
                return;
            }
            for (j, head) in old_buckets.into_iter().enumerate() {
                if head == NONE {
                    continue;
                }
                if self.nodes[head].next == NONE {
                    let idx = (self.nodes[head].hash as usize) & (new_cap - 1);
                    self.buckets[idx] = head;
                } else if self.nodes[head].tree {
                    self.split_tree(head, j, old_cap);
                } else {
                    let mut lo_head = NONE;
                    let mut lo_tail = NONE;
                    let mut hi_head = NONE;
                    let mut hi_tail = NONE;
                    let mut e = head;
                    while e != NONE {
                        let next = self.nodes[e].next;
                        self.nodes[e].next = NONE;
                        if (self.nodes[e].hash as usize & old_cap) == 0 {
                            if lo_tail == NONE {
                                lo_head = e;
                            } else {
                                self.nodes[lo_tail].next = e;
                            }
                            self.nodes[e].prev = lo_tail;
                            lo_tail = e;
                        } else {
                            if hi_tail == NONE {
                                hi_head = e;
                            } else {
                                self.nodes[hi_tail].next = e;
                            }
                            self.nodes[e].prev = hi_tail;
                            hi_tail = e;
                        }
                        e = next;
                    }
                    if lo_head != NONE {
                        self.buckets[j] = lo_head;
                    }
                    if hi_head != NONE {
                        self.buckets[j + old_cap] = hi_head;
                    }
                }
            }
        }
        fn put_tree_val(&mut self, index: usize, root: usize, hash: u32, pos: (i32, i32, i32)) {
            let mut p = root;
            loop {
                let dir = cmp_key(self.nodes[p].hash, self.nodes[p].pos, hash, pos);
                if dir == 0 {
                    return;
                }
                let next_p = if dir <= 0 {
                    self.nodes[p].left
                } else {
                    self.nodes[p].right
                };
                if next_p == NONE {
                    let xp = p;
                    let xpn = self.nodes[xp].next;
                    let n = self.new_node(pos, hash, true);
                    if dir <= 0 {
                        self.nodes[xp].left = n;
                    } else {
                        self.nodes[xp].right = n;
                    }
                    self.nodes[xp].next = n;
                    self.nodes[n].next = xpn;
                    self.nodes[n].parent = xp;
                    self.nodes[n].prev = xp;
                    if xpn != NONE {
                        self.nodes[xpn].prev = n;
                    }
                    let new_root = self.balance_insertion(root, n);
                    self.move_root_to_front(index, new_root);
                    return;
                }
                p = next_p;
            }
        }
        fn insert(&mut self, pos: (i32, i32, i32)) {
            if self.cap == 0 {
                self.resize();
            }
            let hash = spread(pos);
            let index = (hash as usize) & (self.cap - 1);
            let head = self.buckets[index];
            if head == NONE {
                let n = self.new_node(pos, hash, false);
                self.buckets[index] = n;
            } else if self.nodes[head].tree {
                self.put_tree_val(index, head, hash, pos);
            } else {
                let mut p = head;
                let mut bin_count = 0usize;
                loop {
                    let next = self.nodes[p].next;
                    if next == NONE {
                        let n = self.new_node(pos, hash, false);
                        self.nodes[p].next = n;
                        self.nodes[n].prev = p;
                        if bin_count >= 7 {
                            self.treeify_bin(index, hash);
                        }
                        break;
                    }
                    if self.nodes[next].hash == hash && self.nodes[next].pos == pos {
                        return;
                    }
                    p = next;
                    bin_count += 1;
                }
            }
            self.len += 1;
            if self.len > self.threshold {
                self.resize();
            }
        }
        fn iteration_order(self) -> Vec<(i32, i32, i32)> {
            let mut out = Vec::with_capacity(self.len);
            for head in self.buckets {
                let mut e = head;
                while e != NONE {
                    out.push(self.nodes[e].pos);
                    e = self.nodes[e].next;
                }
            }
            out
        }
    }
    let mut sim = Sim::new();
    for &p in points {
        sim.insert(p);
    }
    sim.iteration_order()
}

struct OwGrid<'a> {
    dim: i32,
    min_cx: i32,
    min_cz: i32,
    min_y: i32,
    max_y: i32,
    zoom_seed: i64,
    grid: &'a mut [Chunk],
    /// Snapshot of `WORLD_SURFACE_WG` (`y + 1` of highest non-air block) taken before decoration.
    world_surface_wg: Cow<'a, [i32]>,
    /// Snapshot of `OCEAN_FLOOR_WG` (`y + 1` of highest non-air non-fluid block) taken before decoration.
    ocean_floor_wg: Cow<'a, [i32]>,
    present_biomes: Option<&'a BiomeMask>,
}

/// Snapshots `WORLD_SURFACE_WG` (`y + 1` of highest non-air block) across a square terrain grid.
pub fn snapshot_world_surface_wg(min_y: i32, height: i32, grid: &[Chunk]) -> Vec<i32> {
    let dim = (grid.len() as f64).sqrt().round() as usize;
    let max_y = min_y + height - 1;
    let b = LushBlocks::get();
    let (air, cave_air, void_air) = (b.air, b.cave_air, b.void_air);
    let side = dim * 16;
    let mut world_surface_wg = vec![min_y; side * side];
    for cz in 0..dim {
        for cx in 0..dim {
            let c = &grid[cz * dim + cx];
            let sections = c.sections();
            for lz in 0..16usize {
                for lx in 0..16usize {
                    let mut top = min_y;
                    'col: for (sec_idx, sec) in sections.iter().enumerate().rev() {
                        if sec.is_empty() {
                            continue;
                        }
                        let sec_base_y = min_y + (sec_idx as i32) * 16;
                        let top_ly = (max_y - sec_base_y).min(15);
                        if top_ly < 0 {
                            continue;
                        }
                        for ly in (0..=(top_ly as usize)).rev() {
                            let s = sec.get_block(lx, ly, lz);
                            if s != air && s != cave_air && s != void_air {
                                top = sec_base_y + ly as i32 + 1;
                                break 'col;
                            }
                        }
                    }
                    world_surface_wg[(cz * 16 + lz) * side + (cx * 16 + lx)] = top;
                }
            }
        }
    }
    world_surface_wg
}

impl<'a> OwGrid<'a> {
    #[allow(clippy::too_many_arguments)]
    fn run_generic_range(
        &mut self,
        pack: &OverworldDecorPack,
        lo: i32,
        hi: i32,
        seed: i64,
        cx: i32,
        cz: i32,
        min_y: i32,
        height: i32,
    ) {
        if lo >= hi {
            return;
        }
        let mut dg = DecoGrid {
            dim: self.dim,
            min_cx: self.min_cx,
            min_cz: self.min_cz,
            min_y: self.min_y,
            max_y: self.max_y,
            zoom_seed: self.zoom_seed,
            grid: self.grid,
            wg_heights: Some((&self.world_surface_wg, &self.ocean_floor_wg)),
        };
        if let Some(present) = self.present_biomes {
            pack.apply_step9_range_with_biomes(
                &mut dg, seed, min_y, height, cx, cz, lo, hi, present,
            );
        } else {
            pack.apply_step9_range(&mut dg, seed, min_y, height, cx, cz, lo, hi);
        }
    }

    fn from_snapshots(
        zoom_seed: i64,
        center: ChunkPos,
        min_y: i32,
        height: i32,
        grid: &'a mut [Chunk],
        world_surface_wg: Cow<'a, [i32]>,
        ocean_floor_wg: Cow<'a, [i32]>,
        present_biomes: Option<&'a BiomeMask>,
    ) -> Self {
        let dim = (grid.len() as f64).sqrt().round() as i32;
        let half = dim / 2;
        let max_y = min_y + height - 1;
        Self {
            dim,
            min_cx: center.x - half,
            min_cz: center.z - half,
            min_y,
            max_y,
            zoom_seed,
            grid,
            world_surface_wg,
            ocean_floor_wg,
            present_biomes,
        }
    }

    fn new(
        seed: i64,
        center: ChunkPos,
        min_y: i32,
        height: i32,
        grid: &'a mut [Chunk],
        present_biomes: Option<&'a BiomeMask>,
    ) -> Self {
        let ws = snapshot_world_surface_wg(min_y, height, grid);
        let of = super::ore_feature::snapshot_ocean_floor_wg(min_y, height, grid);
        Self::from_snapshots(
            obfuscate_seed_sha256(seed),
            center,
            min_y,
            height,
            grid,
            Cow::Owned(ws),
            Cow::Owned(of),
            present_biomes,
        )
    }

    #[inline]
    fn ocean_floor_wg_y(&self, wx: i32, wz: i32) -> i32 {
        let side = self.dim * 16;
        let gx = wx - self.min_cx * 16;
        let gz = wz - self.min_cz * 16;
        if (0..side).contains(&gx) && (0..side).contains(&gz) {
            self.ocean_floor_wg[(gz as usize) * (side as usize) + (gx as usize)]
        } else {
            self.min_y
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
}

struct LushBlocks {
    air: u32,
    cave_air: u32,
    void_air: u32,
    water: u32,
    moss_block: u32,
    clay: u32,
    moss_carpet: u32,
    short_grass: u32,
    tall_grass_lower: u32,
    tall_grass_upper: u32,
    azalea: u32,
    flowering_azalea: u32,
    spore_blossom: u32,
    cave_vines_plant: u32,
    cave_vines_plant_berries: u32,
    /// `cave_vines[berries as usize][age - 23]` for age 23..=25
    cave_vines_head: [[u32; 3]; 2],
    /// `[facing_idx][half_upper][waterlogged]` for E, W, N, S
    small_dripleaf: [[[u32; 2]; 2]; 4],
    /// `[facing_idx][waterlogged]` for E, W, S, N
    big_dripleaf_stem: [[u32; 2]; 4],
    big_dripleaf: [[u32; 2]; 4],
    moss_replaceable: Vec<u32>,
    lush_ground_replaceable: Vec<u32>,
    non_solid_plants: Vec<u32>,
    lush_caves_biome: u32,
}

impl LushBlocks {
    fn get() -> &'static Self {
        static CACHE: OnceLock<LushBlocks> = OnceLock::new();
        CACHE.get_or_init(Self::load)
    }

    fn load() -> Self {
        let air = st("minecraft:air");
        let cave_air = st("minecraft:cave_air");
        let void_air = st("minecraft:void_air");
        let water = st("minecraft:water");
        let moss_block = st("minecraft:moss_block");
        let clay = st("minecraft:clay");
        let moss_carpet = st("minecraft:moss_carpet");
        let short_grass = st("minecraft:short_grass");
        let tall_grass_lower = st_props("minecraft:tall_grass", &[("half", "lower")]);
        let tall_grass_upper = st_props("minecraft:tall_grass", &[("half", "upper")]);
        let azalea = st("minecraft:azalea");
        let flowering_azalea = st("minecraft:flowering_azalea");
        let spore_blossom = st("minecraft:spore_blossom");
        let cave_vines_plant = st_props("minecraft:cave_vines_plant", &[("berries", "false")]);
        let cave_vines_plant_berries =
            st_props("minecraft:cave_vines_plant", &[("berries", "true")]);

        let mut cave_vines_head = [[0u32; 3]; 2];
        for (bi, bstr) in ["false", "true"].iter().enumerate() {
            for (ai, age) in ["23", "24", "25"].iter().enumerate() {
                cave_vines_head[bi][ai] =
                    st_props("minecraft:cave_vines", &[("age", age), ("berries", bstr)]);
            }
        }

        // Order matches dripleaf.json: small_dripleaf [east, west, north(default), south]
        let sd_dirs = ["east", "west", "north", "south"];
        let mut small_dripleaf = [[[0u32; 2]; 2]; 4];
        for (di, dir) in sd_dirs.iter().enumerate() {
            for (hi, half) in ["lower", "upper"].iter().enumerate() {
                for (wi, wl) in ["false", "true"].iter().enumerate() {
                    small_dripleaf[di][hi][wi] = st_props(
                        "minecraft:small_dripleaf",
                        &[("facing", dir), ("half", half), ("waterlogged", wl)],
                    );
                }
            }
        }

        // Order matches dripleaf.json: big_dripleaf [east, west, south, north]
        let bd_dirs = ["east", "west", "south", "north"];
        let mut big_dripleaf_stem = [[0u32; 2]; 4];
        let mut big_dripleaf = [[0u32; 2]; 4];
        for (di, dir) in bd_dirs.iter().enumerate() {
            for (wi, wl) in ["false", "true"].iter().enumerate() {
                big_dripleaf_stem[di][wi] = st_props(
                    "minecraft:big_dripleaf_stem",
                    &[("facing", dir), ("waterlogged", wl)],
                );
                big_dripleaf[di][wi] = st_props(
                    "minecraft:big_dripleaf",
                    &[("facing", dir), ("tilt", "none"), ("waterlogged", wl)],
                );
            }
        }

        // Include every state (notably deepslate axes and cave vine ages).
        let moss_replaceable = super::overworld_decor::tag_states("minecraft:moss_replaceable");
        let lush_ground_replaceable =
            super::overworld_decor::tag_states("minecraft:lush_ground_replaceable");

        let mut non_solid_plants = vec![
            moss_carpet,
            short_grass,
            tall_grass_lower,
            tall_grass_upper,
            azalea,
            flowering_azalea,
            spore_blossom,
            cave_vines_plant,
            cave_vines_plant_berries,
            st_props("minecraft:vine", &[("up", "true")]),
            st_props("minecraft:vine", &[("north", "true")]),
            st_props("minecraft:vine", &[("south", "true")]),
            st_props("minecraft:vine", &[("west", "true")]),
            st_props("minecraft:vine", &[("east", "true")]),
            st("minecraft:brown_mushroom"),
            st("minecraft:red_mushroom"),
            st("minecraft:torch"),
            st_props("minecraft:wall_torch", &[("facing", "north")]),
            st_props("minecraft:wall_torch", &[("facing", "south")]),
            st_props("minecraft:wall_torch", &[("facing", "west")]),
            st_props("minecraft:wall_torch", &[("facing", "east")]),
            st("minecraft:cobweb"),
        ];
        for b in &cave_vines_head {
            non_solid_plants.extend_from_slice(b);
        }
        for d in &small_dripleaf {
            for h in d {
                non_solid_plants.extend_from_slice(h);
            }
        }
        for d in &big_dripleaf_stem {
            non_solid_plants.extend_from_slice(d);
        }
        for d in &big_dripleaf {
            non_solid_plants.extend_from_slice(d);
        }
        // Include all 128 glow_lichen states as non-solid (does not block motion)
        let bools = ["false", "true"];
        for d in 0..2 {
            for u in 0..2 {
                for n in 0..2 {
                    for s in 0..2 {
                        for w in 0..2 {
                            for e in 0..2 {
                                for wl in 0..2 {
                                    non_solid_plants.push(st_props(
                                        "minecraft:glow_lichen",
                                        &[
                                            ("down", bools[d]),
                                            ("east", bools[e]),
                                            ("north", bools[n]),
                                            ("south", bools[s]),
                                            ("up", bools[u]),
                                            ("waterlogged", bools[wl]),
                                            ("west", bools[w]),
                                        ],
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }

        Self {
            air,
            cave_air,
            void_air,
            water,
            moss_block,
            clay,
            moss_carpet,
            short_grass,
            tall_grass_lower,
            tall_grass_upper,
            azalea,
            flowering_azalea,
            spore_blossom,
            cave_vines_plant,
            cave_vines_plant_berries,
            cave_vines_head,
            small_dripleaf,
            big_dripleaf_stem,
            big_dripleaf,
            moss_replaceable,
            lush_ground_replaceable,
            non_solid_plants,
            lush_caves_biome: biome_id("minecraft:lush_caves"),
        }
    }

    #[inline]
    fn is_air(&self, s: u32) -> bool {
        s == self.air || s == self.cave_air || s == self.void_air
    }

    #[inline]
    fn is_solid(&self, s: u32) -> bool {
        !self.is_air(s)
            && !GameRegistries::global().is_fluid_state(s)
            && !self.non_solid_plants.contains(&s)
    }

    #[inline]
    fn is_face_sturdy(&self, s: u32, face_up: bool) -> bool {
        if face_up && (s == self.azalea || s == self.flowering_azalea) {
            return true;
        }
        self.is_solid(s)
    }

    #[inline]
    fn is_cave_vine(&self, s: u32) -> bool {
        s == self.cave_vines_plant
            || s == self.cave_vines_plant_berries
            || self.cave_vines_head[0].contains(&s)
            || self.cave_vines_head[1].contains(&s)
    }

    fn set_waterlogged(&self, s: u32) -> Option<u32> {
        for di in 0..4 {
            for hi in 0..2 {
                if s == self.small_dripleaf[di][hi][0] {
                    return Some(self.small_dripleaf[di][hi][1]);
                }
            }
            if s == self.big_dripleaf_stem[di][0] {
                return Some(self.big_dripleaf_stem[di][1]);
            }
            if s == self.big_dripleaf[di][0] {
                return Some(self.big_dripleaf[di][1]);
            }
        }
        None
    }
}

/// Exact Paper `EnvironmentScanPlacement` scanning vertically (`dy = +1` or `-1`) for a solid block
/// while traversing air blocks, up to `max_steps`.
fn env_scan_solid(
    world: &OwGrid<'_>,
    b: &LushBlocks,
    x: i32,
    start_y: i32,
    z: i32,
    dy: i32,
    max_steps: i32,
) -> Option<i32> {
    let mut y = start_y;
    if !b.is_air(world.get(x, y, z)) {
        return None;
    }
    for _ in 0..max_steps {
        if b.is_solid(world.get(x, y, z)) {
            return Some(y);
        }
        y += dy;
        if y < world.min_y || y > world.max_y {
            return None;
        }
        if !b.is_air(world.get(x, y, z)) {
            break;
        }
    }
    if b.is_solid(world.get(x, y, z)) {
        Some(y)
    } else {
        None
    }
}

/// Exact Paper `BlockColumnFeature` for `cave_vine` / `cave_vine_in_moss` (direction=DOWN, prioritizeTip=true).
fn place_cave_vine_column(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    ox: i32,
    oy: i32,
    oz: i32,
    in_moss: bool,
) {
    let body_h = if in_moss {
        // weighted: uniform(0,3) weight 5, uniform(1,7) weight 1 (total 6)
        let r = rng.next_u32_bounded(6);
        if r < 5 {
            next_inclusive(rng, 0, 3)
        } else {
            next_inclusive(rng, 1, 7)
        }
    } else {
        // weighted: uniform(0,19) weight 2, uniform(0,2) weight 3, uniform(0,6) weight 10 (total 15)
        let r = rng.next_u32_bounded(15);
        if r < 2 {
            next_inclusive(rng, 0, 19)
        } else if r < 5 {
            next_inclusive(rng, 0, 2)
        } else {
            next_inclusive(rng, 0, 6)
        }
    };
    let mut layer_heights = [body_h, 1];
    let total_height = body_h + 1;

    // BlockColumnFeature checks allowedPlacement starting at origin + direction (oy - 1)!
    let mut next_y = oy - 1;
    for y_step in 0..total_height {
        if !b.is_air(world.get(ox, next_y, oz)) {
            // truncate with prioritizeTip = true (shrinks layer 0 first, then layer 1)
            let mut to_remove = total_height - y_step;
            for lh in &mut layer_heights {
                if to_remove <= 0 {
                    break;
                }
                let take = (*lh).min(to_remove);
                *lh -= take;
                to_remove -= take;
            }
            break;
        }
        next_y -= 1;
    }

    let mut py = oy;
    // Layer 0: cave_vines_body (weighted: berries=false w=4, berries=true w=1)
    for _ in 0..layer_heights[0] {
        let st_body = if rng.next_u32_bounded(5) < 4 {
            b.cave_vines_plant
        } else {
            b.cave_vines_plant_berries
        };
        world.set(ox, py, oz, st_body);
        py -= 1;
    }
    // Layer 1: cave_vines_head (randomized_int age 23..=25 over weighted berries=false w=4, berries=true w=1)
    if layer_heights[1] > 0 {
        let berries_idx = usize::from(rng.next_u32_bounded(5) >= 4);
        let age_idx = rng.next_u32_bounded(3) as usize;
        world.set(ox, py, oz, b.cave_vines_head[berries_idx][age_idx]);
    }
}

/// Exact Paper `moss_vegetation` (`SimpleBlockFeature` with weighted provider).
fn place_moss_vegetation(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    x: i32,
    y: i32,
    z: i32,
) {
    // weights: flowering_azalea(4), azalea(7), moss_carpet(25), short_grass(50), tall_grass(10) -> total 96
    let r = rng.next_u32_bounded(96);
    let below = world.get(x, y - 1, z);
    let valid_ground = below == b.moss_block || b.moss_replaceable.contains(&below);
    if !valid_ground {
        return;
    }
    if r < 4 {
        world.set(x, y, z, b.flowering_azalea);
    } else if r < 11 {
        world.set(x, y, z, b.azalea);
    } else if r < 36 {
        world.set(x, y, z, b.moss_carpet);
    } else if r < 86 {
        world.set(x, y, z, b.short_grass);
    } else if b.is_air(world.get(x, y + 1, z)) {
        world.set(x, y, z, b.tall_grass_lower);
        world.set(x, y + 1, z, b.tall_grass_upper);
    }
}

/// Exact Paper `dripleaf` (`SimpleRandomSelector` of 5 features: 1 small_dripleaf + 4 big_dripleaf).
fn place_dripleaf(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    x: i32,
    y: i32,
    z: i32,
) -> bool {
    let pick = rng.next_u32_bounded(5);
    if pick == 0 {
        // small_dripleaf: weighted 4 facings (E, W, N, S)
        let dir = rng.next_u32_bounded(4) as usize;
        let below = world.get(x, y - 1, z);
        let cur = world.get(x, y, z);
        // SmallDripleafBlock.canSurvive: on clay/moss or in water on dirt/sand/etc.
        let can_survive = below == b.clay || below == b.moss_block || cur == b.water;
        if can_survive && b.is_air(world.get(x, y + 1, z)) {
            world.set(x, y, z, b.small_dripleaf[dir][0][0]);
            world.set(x, y + 1, z, b.small_dripleaf[dir][1][0]);
            return true;
        }
        return false;
    }

    // big_dripleaf: dir_idx = pick - 1 (E, W, S, N)
    let dir = (pick - 1) as usize;
    // height weighted: uniform(0,4) weight 2, const 0 weight 1 (total 3)
    let stem_h = if rng.next_u32_bounded(3) < 2 {
        next_inclusive(rng, 0, 4)
    } else {
        0
    };
    let mut layer_heights = [stem_h, 1];
    let total_height = stem_h + 1;

    for (next_y, y_step) in (y + 1..).zip(0..total_height) {
        let s = world.get(x, next_y, z);
        if !b.is_air(s) && s != b.water {
            let mut to_remove = total_height - y_step;
            for lh in &mut layer_heights {
                if to_remove <= 0 {
                    break;
                }
                let take = (*lh).min(to_remove);
                *lh -= take;
                to_remove -= take;
            }
            break;
        }
    }

    let mut py = y;
    for _ in 0..layer_heights[0] {
        world.set(x, py, z, b.big_dripleaf_stem[dir][0]);
        py += 1;
    }
    if layer_heights[1] > 0 {
        world.set(x, py, z, b.big_dripleaf[dir][0]);
    }
    true
}

#[derive(Clone, Copy)]
enum VegKind {
    CaveVineInMoss,
    MossVegetation,
    Dripleaf,
}

#[allow(clippy::too_many_arguments)]
fn place_vegetation_patch(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    ox: i32,
    oy: i32,
    oz: i32,
    ceiling: bool,
    waterlogged: bool,
    ground_state: u32,
    use_lush_ground_replaceable: bool,
    depth_min: i32,
    depth_max: i32,
    extra_bottom_chance: f32,
    vertical_range: i32,
    veg_chance: f32,
    xz_min: i32,
    xz_max: i32,
    extra_edge_chance: f32,
    veg_kind: VegKind,
) {
    let x_radius = next_inclusive(rng, xz_min, xz_max) + 1;
    let z_radius = next_inclusive(rng, xz_min, xz_max) + 1;
    let inwards: i32 = if ceiling { 1 } else { -1 };
    let outwards: i32 = -inwards;

    let mut surface: Vec<(i32, i32, i32)> = Vec::new();
    for dx in -x_radius..=x_radius {
        let is_x_edge = dx == -x_radius || dx == x_radius;
        for dz in -z_radius..=z_radius {
            let is_z_edge = dz == -z_radius || dz == z_radius;
            let is_edge = is_x_edge || is_z_edge;
            let is_corner = is_x_edge && is_z_edge;
            let is_edge_not_corner = is_edge && !is_corner;
            if !is_corner
                && (!is_edge_not_corner
                    || (extra_edge_chance != 0.0 && rng.next_f32() <= extra_edge_chance))
            {
                let px = ox + dx;
                let pz = oz + dz;
                let mut py = oy;

                let mut off = 0;
                while b.is_air(world.get(px, py, pz)) && off < vertical_range {
                    py += inwards;
                    off += 1;
                }
                let mut off2 = 0;
                while !b.is_air(world.get(px, py, pz)) && off2 < vertical_range {
                    py += outwards;
                    off2 += 1;
                }

                let by = py + inwards;
                let below_state = world.get(px, by, pz);
                if b.is_air(world.get(px, py, pz)) && b.is_face_sturdy(below_state, !ceiling) {
                    let mut depth = next_inclusive(rng, depth_min, depth_max);
                    if extra_bottom_chance > 0.0 && rng.next_f32() < extra_bottom_chance {
                        depth += 1;
                    }
                    let mut gy = by;
                    let mut placed = true;
                    for i in 0..depth {
                        let cur = world.get(px, gy, pz);
                        if cur != ground_state {
                            let is_repl = if use_lush_ground_replaceable {
                                b.lush_ground_replaceable.contains(&cur)
                            } else {
                                b.moss_replaceable.contains(&cur)
                            };
                            if !is_repl {
                                placed = i != 0;
                                break;
                            }
                            world.set(px, gy, pz, ground_state);
                            gy += inwards;
                        }
                    }
                    if placed {
                        surface.push((px, by, pz));
                    }
                }
            }
        }
    }

    if surface.is_empty() {
        return;
    }

    let surface_order = java_hashset_iter_order(&surface);
    let veg_surface: Vec<(i32, i32, i32)> = if waterlogged {
        let mut water_insert: Vec<(i32, i32, i32)> = Vec::new();
        for &(sx, sy, sz) in &surface_order {
            let exposed = !b.is_solid(world.get(sx, sy, sz - 1))
                || !b.is_solid(world.get(sx + 1, sy, sz))
                || !b.is_solid(world.get(sx, sy, sz + 1))
                || !b.is_solid(world.get(sx - 1, sy, sz))
                || !b.is_solid(world.get(sx, sy - 1, sz));
            if !exposed {
                water_insert.push((sx, sy, sz));
            }
        }
        for &(sx, sy, sz) in &water_insert {
            world.set(sx, sy, sz, b.water);
        }
        java_hashset_iter_order(&water_insert)
    } else {
        surface_order
    };

    for (sx, sy, sz) in veg_surface {
        if veg_chance > 0.0 && rng.next_f32() < veg_chance {
            let (vx, vy, vz) = if waterlogged {
                (sx, sy, sz)
            } else {
                (sx, sy + outwards, sz)
            };
            match veg_kind {
                VegKind::CaveVineInMoss => {
                    place_cave_vine_column(world, rng, b, vx, vy, vz, true);
                }
                VegKind::MossVegetation => {
                    place_moss_vegetation(world, rng, b, vx, vy, vz);
                }
                VegKind::Dripleaf => {
                    if place_dripleaf(world, rng, b, vx, vy, vz) && waterlogged {
                        let placed = world.get(vx, vy, vz);
                        if let Some(wl) = b.set_waterlogged(placed) {
                            world.set(vx, vy, vz, wl);
                        }
                    }
                }
            }
        }
    }
}

/// Applies Overworld step 9 features for a single chunk `(cx, cz)` using pre-decoration heightmap snapshots.
#[allow(clippy::too_many_arguments)]
pub fn apply_overworld_step9_chunk(
    pack: &OverworldDecorPack,
    seed: i64,
    center_pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid: &mut [Chunk],
    world_surface_wg: &[i32],
    ocean_floor_wg: &[i32],
    cx: i32,
    cz: i32,
) {
    let present = BiomeMask::from_grid(grid);
    let zoom_seed = obfuscate_seed_sha256(seed);
    apply_overworld_step9_chunk_with_biomes(
        pack,
        seed,
        zoom_seed,
        center_pos,
        min_y,
        height,
        grid,
        world_surface_wg,
        ocean_floor_wg,
        cx,
        cz,
        &present,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_overworld_step9_chunk_with_biomes(
    pack: &OverworldDecorPack,
    seed: i64,
    zoom_seed: i64,
    center_pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid: &mut [Chunk],
    world_surface_wg: &[i32],
    ocean_floor_wg: &[i32],
    cx: i32,
    cz: i32,
    present: &BiomeMask,
) {
    let b = LushBlocks::get();
    let tb = TreeBlocks::get();
    let gl = GlowLichenBlocks::get();
    let has_lush = present.contains(b.lush_caves_biome);
    let has_dark_forest = present.contains(tb.dark_forest_biome);
    let has_forest = present.contains(tb.forest_biome);
    let has_birch_forest = present.contains(tb.birch_forest_biome);
    let has_bush_biome = has_patch_bush_biome(present, tb);
    let mut world = OwGrid::from_snapshots(
        zoom_seed,
        center_pos,
        min_y,
        height,
        grid,
        Cow::Borrowed(world_surface_wg),
        Cow::Borrowed(ocean_floor_wg),
        Some(present),
    );
    apply_step9_for_chunk(
        &mut world,
        pack,
        seed,
        min_y,
        height,
        cx,
        cz,
        b,
        tb,
        gl,
        has_lush,
        has_dark_forest,
        has_forest,
        has_birch_forest,
        has_bush_biome,
    );
}

/// Applies Overworld step 9 Lush Caves + Dark Forest / Forest trees & ground patches
/// over a 3x3 chunk grid.
pub fn apply_overworld_step9_features(
    pack: &OverworldDecorPack,
    seed: i64,
    center_pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid: &mut [Chunk],
) {
    let b = LushBlocks::get();
    let tb = TreeBlocks::get();
    let gl = GlowLichenBlocks::get();
    let present = BiomeMask::from_grid(grid);
    let has_lush = present.contains(b.lush_caves_biome);
    let has_dark_forest = present.contains(tb.dark_forest_biome);
    let has_forest = present.contains(tb.forest_biome);
    let has_birch_forest = present.contains(tb.birch_forest_biome);
    let has_bush_biome = has_patch_bush_biome(&present, tb);
    let mut world = OwGrid::new(seed, center_pos, min_y, height, grid, Some(&present));
    let min_cx = center_pos.x - 1;
    let min_cz = center_pos.z - 1;
    for dz in 0..3 {
        for dx in 0..3 {
            apply_step9_for_chunk(
                &mut world,
                pack,
                seed,
                min_y,
                height,
                min_cx + dx,
                min_cz + dz,
                b,
                tb,
                gl,
                has_lush,
                has_dark_forest,
                has_forest,
                has_birch_forest,
                has_bush_biome,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_step9_for_chunk(
    world: &mut OwGrid<'_>,
    pack: &OverworldDecorPack,
    seed: i64,
    min_y: i32,
    height: i32,
    cx: i32,
    cz: i32,
    b: &LushBlocks,
    tb: &TreeBlocks,
    gl: &GlowLichenBlocks,
    has_lush: bool,
    has_dark_forest: bool,
    has_forest: bool,
    has_birch_forest: bool,
    has_bush_biome: bool,
) {
    let origin_x = cx * 16;
    let origin_z = cz * 16;
    let mut rng = WorldgenRandom::new_xoroshiro(0);
    let dec_seed = rng.set_decoration_seed(seed, origin_x, origin_z);

    // Step 9, index 0: minecraft:glow_lichen (present in all Overworld biomes)
    {
        rng.set_feature_seed(dec_seed, 0, 9);
        let count = next_inclusive(&mut rng, 104, 157);
        for _ in 0..count {
            let y = next_inclusive(&mut rng, min_y, 256);
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            if y <= world.ocean_floor_wg_y(x, z) - 13 {
                place_glow_lichen(world, &mut rng, b, tb, gl, x, y, z);
            }
        }
    }

    world.run_generic_range(pack, 1, 21, seed, cx, cz, min_y, height);
    // Step 9, index 20: minecraft:dark_forest_vegetation
    if has_dark_forest && !super::overworld_decor::generic_idx_override(20) {
        rng.set_feature_seed(dec_seed, 20, 9);
        for _ in 0..16 {
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            let surface_y = world.world_surface_y(x, z, b);
            let ocean_y = world.ocean_floor_y(x, z, b, tb);
            if surface_y - ocean_y > 0 {
                continue;
            }
            let y = ocean_y;
            if world.get_biome(x, y, z) == tb.dark_forest_biome {
                place_dark_forest_vegetation(world, &mut rng, b, tb, x, y, z);
            }
        }
    }

    world.run_generic_range(pack, 21, 24, seed, cx, cz, min_y, height);
    world.run_generic_range(pack, 24, 28, seed, cx, cz, min_y, height);
    // Step 9, index 25: minecraft:wildflowers_birch_forest
    if has_birch_forest && !super::overworld_decor::generic_idx_override(25) {
        rng.set_feature_seed(dec_seed, 25, 9);
        for _ in 0..3 {
            if rng.next_f32() >= 0.5_f32 {
                continue;
            }
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            let y = world.motion_blocking_y(x, z, b, tb);
            if world.get_biome(x, y, z) != tb.birch_forest_biome {
                continue;
            }
            for _ in 0..64 {
                let ox = x + sample_trapezoid(&mut rng, -6, 6, 0);
                let oy = y + sample_trapezoid(&mut rng, -2, 2, 0);
                let oz = z + sample_trapezoid(&mut rng, -6, 6, 0);
                if world.in_bounds(ox, oy, oz) && b.is_air(world.get(ox, oy, oz)) {
                    let state = tb.wildflowers[rng.next_u32_bounded(16) as usize];
                    if tb.is_dirt_like(world.get(ox, oy - 1, oz)) {
                        world.set(ox, oy, oz, state);
                    }
                }
            }
        }
    }

    // Step 9, index 27: minecraft:trees_birch
    if has_birch_forest && !super::overworld_decor::generic_idx_override(27) {
        rng.set_feature_seed(dec_seed, 27, 9);
        let count = if rng.next_u32_bounded(10) < 9 { 10 } else { 11 };
        for _ in 0..count {
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            let surface_y = world.world_surface_y(x, z, b);
            let ocean_y = world.ocean_floor_y(x, z, b, tb);
            if surface_y - ocean_y > 0 {
                continue;
            }
            let y = ocean_y;
            let biome = world.get_biome(x, y, z);
            let below = world.get(x, y - 1, z);
            if biome == tb.birch_forest_biome && tb.is_dirt_like(below) {
                place_birch_tree(world, &mut rng, b, tb, x, y, z);
            }
        }
    }

    // Step 9, index 28: minecraft:trees_birch_and_oak_leaf_litter
    world.run_generic_range(pack, 28, 29, seed, cx, cz, min_y, height);
    if has_forest && !super::overworld_decor::generic_idx_override(28) {
        rng.set_feature_seed(dec_seed, 28, 9);
        let count = if rng.next_u32_bounded(10) < 9 { 10 } else { 11 };
        for _ in 0..count {
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            let surface_y = world.world_surface_y(x, z, b);
            let ocean_y = world.ocean_floor_y(x, z, b, tb);
            if surface_y - ocean_y > 0 {
                continue;
            }
            let y = ocean_y;
            if world.get_biome(x, y, z) == tb.forest_biome {
                place_forest_tree(world, &mut rng, b, tb, x, y, z);
            }
        }
    }

    world.run_generic_range(pack, 29, 30, seed, cx, cz, min_y, height);

    // Step 9, indices 30..=35: Lush Caves
    if has_lush {
        // Step 9, index 30: minecraft:lush_caves_ceiling_vegetation
        rng.set_feature_seed(dec_seed, 30, 9);
        for _ in 0..125 {
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            let y = next_inclusive(&mut rng, min_y, 256);
            if let Some(hit_y) = env_scan_solid(world, b, x, y, z, 1, 12) {
                let py = hit_y - 1;
                if world.get_biome(x, py, z) == b.lush_caves_biome {
                    place_vegetation_patch(
                        world,
                        &mut rng,
                        b,
                        x,
                        py,
                        z,
                        true,
                        false,
                        b.moss_block,
                        false,
                        1,
                        2,
                        0.0,
                        5,
                        0.08,
                        4,
                        7,
                        0.3,
                        VegKind::CaveVineInMoss,
                    );
                }
            }
        }

        // Step 9, index 31: minecraft:cave_vines
        rng.set_feature_seed(dec_seed, 31, 9);
        for _ in 0..188 {
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            let y = next_inclusive(&mut rng, min_y, 256);
            if let Some(hit_y) = env_scan_solid(world, b, x, y, z, 1, 12) {
                let py = hit_y - 1;
                if world.get_biome(x, py, z) == b.lush_caves_biome {
                    place_cave_vine_column(world, &mut rng, b, x, py, z, false);
                }
            }
        }

        // Step 9, index 32: minecraft:lush_caves_clay
        rng.set_feature_seed(dec_seed, 32, 9);
        for _ in 0..62 {
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            let y = next_inclusive(&mut rng, min_y, 256);
            if let Some(hit_y) = env_scan_solid(world, b, x, y, z, -1, 12) {
                let py = hit_y + 1;
                if world.get_biome(x, py, z) == b.lush_caves_biome {
                    let use_true = rng.next_bool();
                    if use_true {
                        // clay_with_dripleaves
                        place_vegetation_patch(
                            world,
                            &mut rng,
                            b,
                            x,
                            py,
                            z,
                            false,
                            false,
                            b.clay,
                            true,
                            3,
                            3,
                            0.8,
                            2,
                            0.05,
                            4,
                            7,
                            0.7,
                            VegKind::Dripleaf,
                        );
                    } else {
                        // clay_pool_with_dripleaves
                        place_vegetation_patch(
                            world,
                            &mut rng,
                            b,
                            x,
                            py,
                            z,
                            false,
                            true,
                            b.clay,
                            true,
                            3,
                            3,
                            0.8,
                            5,
                            0.1,
                            4,
                            7,
                            0.7,
                            VegKind::Dripleaf,
                        );
                    }
                }
            }
        }

        // Step 9, index 33: minecraft:lush_caves_vegetation
        rng.set_feature_seed(dec_seed, 33, 9);
        for _ in 0..125 {
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            let y = next_inclusive(&mut rng, min_y, 256);
            if let Some(hit_y) = env_scan_solid(world, b, x, y, z, -1, 12) {
                let py = hit_y + 1;
                if world.get_biome(x, py, z) == b.lush_caves_biome {
                    place_vegetation_patch(
                        world,
                        &mut rng,
                        b,
                        x,
                        py,
                        z,
                        false,
                        false,
                        b.moss_block,
                        false,
                        1,
                        1,
                        0.0,
                        5,
                        0.8,
                        4,
                        7,
                        0.3,
                        VegKind::MossVegetation,
                    );
                }
            }
        }

        world.run_generic_range(pack, 34, 35, seed, cx, cz, min_y, height);
        // Step 9, index 35: minecraft:spore_blossom
        rng.set_feature_seed(dec_seed, 35, 9);
        for _ in 0..25 {
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            let y = next_inclusive(&mut rng, min_y, 256);
            if let Some(hit_y) = env_scan_solid(world, b, x, y, z, 1, 12) {
                let py = hit_y - 1;
                if world.get_biome(x, py, z) == b.lush_caves_biome
                    && world.in_bounds(x, py, z)
                    && b.is_solid(world.get(x, py + 1, z))
                    && !b.is_cave_vine(world.get(x, py, z))
                {
                    world.set(x, py, z, b.spore_blossom);
                }
            }
        }

        // Step 9, index 36: minecraft:classic_vines_cave_feature
        rng.set_feature_seed(dec_seed, 36, 9);
        for _ in 0..256 {
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            let y = next_inclusive(&mut rng, min_y, 256);
            if world.get_biome(x, y, z) == b.lush_caves_biome
                && world.in_bounds(x, y, z)
                && b.is_air(world.get(x, y, z))
            {
                // VinesFeature: Direction.values() excluding DOWN -> UP, NORTH, SOUTH, WEST, EAST
                let vine_dirs = [
                    (0, 1, 0, tb.vine_up),
                    (0, 0, -1, tb.vine_north),
                    (0, 0, 1, tb.vine_south),
                    (-1, 0, 0, tb.vine_west),
                    (1, 0, 0, tb.vine_east),
                ];
                for (dx, dy, dz, vst) in vine_dirs {
                    let nb = world.get(x + dx, y + dy, z + dz);
                    if b.is_solid(nb) && !tb.is_leaves(nb) && !tb.is_non_solid_decor(nb) {
                        world.set(x, y, z, vst);
                        break;
                    }
                }
            }
        }
    } // end if has_lush

    world.run_generic_range(pack, 37, 54, seed, cx, cz, min_y, height);
    // Step 9, index 54: minecraft:patch_bush
    if has_bush_biome {
        rng.set_feature_seed(dec_seed, 54, 9);
        if rng.next_f32() < 1.0_f32 / 4.0_f32 {
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            let y = world.motion_blocking_y(x, z, b, tb);
            let bid = world.get_biome(x, y, z);
            if is_patch_bush_biome(bid, tb) {
                for _ in 0..24 {
                    let ox = x + sample_trapezoid(&mut rng, -5, 5, 0);
                    let oy = y + sample_trapezoid(&mut rng, -3, 3, 0);
                    let oz = z + sample_trapezoid(&mut rng, -5, 5, 0);
                    if world.in_bounds(ox, oy, oz)
                        && b.is_air(world.get(ox, oy, oz))
                        && tb.is_dirt_like(world.get(ox, oy - 1, oz))
                    {
                        world.set(ox, oy, oz, tb.bush);
                    }
                }
            }
        }
    }

    world.run_generic_range(pack, 55, 80, seed, cx, cz, min_y, height);
    // Step 9, index 80: minecraft:patch_leaf_litter (dark_forest only)
    if has_dark_forest {
        rng.set_feature_seed(dec_seed, 80, 9);
        for _ in 0..2 {
            let x = origin_x + rng.next_u32_bounded(16) as i32;
            let z = origin_z + rng.next_u32_bounded(16) as i32;
            let y = world.world_surface_wg_y(x, z, b);
            let bid = world.get_biome(x, y, z);
            if bid == tb.dark_forest_biome {
                for _ in 0..32 {
                    let ox = x + sample_trapezoid(&mut rng, -7, 7, 0);
                    let oy = y + sample_trapezoid(&mut rng, -3, 3, 0);
                    let oz = z + sample_trapezoid(&mut rng, -7, 7, 0);
                    if world.in_bounds(ox, oy, oz)
                        && b.is_air(world.get(ox, oy, oz))
                        && world.get(ox, oy - 1, oz) == tb.grass_block
                    {
                        let ll = tb.leaf_litter_1_3[rng.next_u32_bounded(12) as usize];
                        world.set(ox, oy, oz, ll);
                    }
                }
            }
        }
    }

    world.run_generic_range(pack, 81, 109, seed, cx, cz, min_y, height);
}

struct TreeBlocks {
    dirt: u32,
    grass_block: u32,
    podzol: u32,
    coarse_dirt: u32,
    mycelium: u32,
    rooted_dirt: u32,
    moss_block: u32,
    mud: u32,
    dark_oak_log: u32,
    oak_log: u32,
    oak_log_x: u32,
    oak_log_z: u32,
    birch_log: u32,
    birch_log_x: u32,
    birch_log_z: u32,
    red_mushroom: u32,
    brown_mushroom: u32,
    vine_up: u32,
    vine_east: u32,
    vine_west: u32,
    vine_south: u32,
    vine_north: u32,
    /// `[distance - 1]` for distance 1..=7
    dark_oak_leaves: [u32; 7],
    oak_leaves: [u32; 7],
    birch_leaves: [u32; 7],
    /// 12 entries: segments 1..=3 x (north, east, south, west)
    leaf_litter_1_3: [u32; 12],
    /// 16 entries: segments 1..=4 x (north, east, south, west)
    leaf_litter_1_4: [u32; 16],
    mushroom_stem: u32,
    /// `red_mushroom_block` with `down=false`, indexed by `(up<<4)|(west<<3)|(east<<2)|(north<<1)|south`
    red_mushroom_cap: [u32; 32],
    /// `brown_mushroom_block` with `up=true, down=false`, indexed by `(west<<3)|(east<<2)|(north<<1)|south`
    brown_mushroom_cap: [u32; 16],
    poppy: u32,
    dandelion: u32,
    seagrass: u32,
    tall_seagrass_lower: u32,
    tall_seagrass_upper: u32,
    lily_of_the_valley: u32,
    /// `[lilac, rose_bush, peony]` as `(lower, upper)`
    tall_flowers: [(u32, u32); 3],
    /// `minecraft:wildflowers` states in vanilla weighted-list order (default first,
    /// then `flower_amount` 1..=4 x remaining facings east/south/west).
    wildflowers: [u32; 16],
    bush: u32,
    dark_forest_biome: u32,
    forest_biome: u32,
    birch_forest_biome: u32,
    river_biome: u32,
    plains_biome: u32,
    frozen_river_biome: u32,
    old_growth_birch_forest_biome: u32,
    windswept_forest_biome: u32,
    windswept_hills_biome: u32,
    windswept_gravelly_hills_biome: u32,
}

/// Exact `BlockTags.REPLACEABLE_BY_TREES` state membership (`TreeFeature.validTreePos`,
/// excluding the separate `isAir()` check). Built once from the vanilla block tag table.
fn replaceable_by_trees_state(state: u32) -> bool {
    static FLAGS: OnceLock<Vec<bool>> = OnceLock::new();
    let flags = FLAGS.get_or_init(|| {
        let regs = GameRegistries::global();
        let tags = TagRegistry::global();
        let mut flags = vec![false; regs.total_block_states() as usize];
        for (_, ident, _) in regs.blocks.iter() {
            let name = ident.to_string();
            if !tags.has_block_tag("minecraft:replaceable_by_trees", &name) {
                continue;
            }
            if let Some((first, count, _)) = regs.block_state_range(&name) {
                for id in first..first + count {
                    if let Some(slot) = flags.get_mut(id as usize) {
                        *slot = true;
                    }
                }
            }
        }
        flags
    });
    flags.get(state as usize).copied().unwrap_or(false)
}

impl TreeBlocks {
    fn get() -> &'static Self {
        static CACHE: OnceLock<TreeBlocks> = OnceLock::new();
        CACHE.get_or_init(Self::load)
    }

    fn load() -> Self {
        let load_leaves = |name: &str| -> [u32; 7] {
            let mut arr = [0u32; 7];
            for (i, d) in ["1", "2", "3", "4", "5", "6", "7"].iter().enumerate() {
                arr[i] = st_props(
                    name,
                    &[
                        ("distance", d),
                        ("persistent", "false"),
                        ("waterlogged", "false"),
                    ],
                );
            }
            arr
        };
        let dirs = ["north", "east", "south", "west"];
        let mut leaf_litter_1_3 = [0u32; 12];
        let mut leaf_litter_1_4 = [0u32; 16];
        for (si, seg) in ["1", "2", "3", "4"].iter().enumerate() {
            for (di, dir) in dirs.iter().enumerate() {
                let id = st_props(
                    "minecraft:leaf_litter",
                    &[("facing", dir), ("segment_amount", seg)],
                );
                leaf_litter_1_4[si * 4 + di] = id;
                if si < 3 {
                    leaf_litter_1_3[si * 4 + di] = id;
                }
            }
        }
        let mushroom_stem = st_props(
            "minecraft:mushroom_stem",
            &[
                ("down", "false"),
                ("east", "true"),
                ("north", "true"),
                ("south", "true"),
                ("up", "false"),
                ("west", "true"),
            ],
        );
        let tf = |b: bool| if b { "true" } else { "false" };
        let mut red_mushroom_cap = [0u32; 32];
        for mask in 0..32usize {
            red_mushroom_cap[mask] = st_props(
                "minecraft:red_mushroom_block",
                &[
                    ("down", "false"),
                    ("up", tf((mask & 16) != 0)),
                    ("west", tf((mask & 8) != 0)),
                    ("east", tf((mask & 4) != 0)),
                    ("north", tf((mask & 2) != 0)),
                    ("south", tf((mask & 1) != 0)),
                ],
            );
        }
        let mut brown_mushroom_cap = [0u32; 16];
        for mask in 0..16usize {
            brown_mushroom_cap[mask] = st_props(
                "minecraft:brown_mushroom_block",
                &[
                    ("down", "false"),
                    ("up", "true"),
                    ("west", tf((mask & 8) != 0)),
                    ("east", tf((mask & 4) != 0)),
                    ("north", tf((mask & 2) != 0)),
                    ("south", tf((mask & 1) != 0)),
                ],
            );
        }
        Self {
            dirt: st("minecraft:dirt"),
            grass_block: st("minecraft:grass_block"),
            podzol: st("minecraft:podzol"),
            coarse_dirt: st("minecraft:coarse_dirt"),
            mycelium: st("minecraft:mycelium"),
            rooted_dirt: st("minecraft:rooted_dirt"),
            moss_block: st("minecraft:moss_block"),
            mud: st("minecraft:mud"),
            dark_oak_log: st_props("minecraft:dark_oak_log", &[("axis", "y")]),
            oak_log: st_props("minecraft:oak_log", &[("axis", "y")]),
            oak_log_x: st_props("minecraft:oak_log", &[("axis", "x")]),
            oak_log_z: st_props("minecraft:oak_log", &[("axis", "z")]),
            birch_log: st_props("minecraft:birch_log", &[("axis", "y")]),
            birch_log_x: st_props("minecraft:birch_log", &[("axis", "x")]),
            birch_log_z: st_props("minecraft:birch_log", &[("axis", "z")]),
            red_mushroom: st("minecraft:red_mushroom"),
            brown_mushroom: st("minecraft:brown_mushroom"),
            vine_up: st_props("minecraft:vine", &[("up", "true")]),
            vine_east: st_props("minecraft:vine", &[("east", "true")]),
            vine_west: st_props("minecraft:vine", &[("west", "true")]),
            vine_south: st_props("minecraft:vine", &[("south", "true")]),
            vine_north: st_props("minecraft:vine", &[("north", "true")]),
            dark_oak_leaves: load_leaves("minecraft:dark_oak_leaves"),
            oak_leaves: load_leaves("minecraft:oak_leaves"),
            birch_leaves: load_leaves("minecraft:birch_leaves"),
            leaf_litter_1_3,
            leaf_litter_1_4,
            mushroom_stem,
            red_mushroom_cap,
            brown_mushroom_cap,
            poppy: st("minecraft:poppy"),
            dandelion: st("minecraft:dandelion"),
            seagrass: st("minecraft:seagrass"),
            tall_seagrass_lower: st_props("minecraft:tall_seagrass", &[("half", "lower")]),
            tall_seagrass_upper: st_props("minecraft:tall_seagrass", &[("half", "upper")]),
            lily_of_the_valley: st("minecraft:lily_of_the_valley"),
            tall_flowers: [
                (
                    st_props("minecraft:lilac", &[("half", "lower")]),
                    st_props("minecraft:lilac", &[("half", "upper")]),
                ),
                (
                    st_props("minecraft:rose_bush", &[("half", "lower")]),
                    st_props("minecraft:rose_bush", &[("half", "upper")]),
                ),
                (
                    st_props("minecraft:peony", &[("half", "lower")]),
                    st_props("minecraft:peony", &[("half", "upper")]),
                ),
            ],
            wildflowers: load_wildflowers(),
            bush: st("minecraft:bush"),
            dark_forest_biome: biome_id("minecraft:dark_forest"),
            forest_biome: biome_id("minecraft:forest"),
            birch_forest_biome: biome_id("minecraft:birch_forest"),
            river_biome: biome_id("minecraft:river"),
            plains_biome: biome_id("minecraft:plains"),
            frozen_river_biome: biome_id("minecraft:frozen_river"),
            old_growth_birch_forest_biome: biome_id("minecraft:old_growth_birch_forest"),
            windswept_forest_biome: biome_id("minecraft:windswept_forest"),
            windswept_hills_biome: biome_id("minecraft:windswept_hills"),
            windswept_gravelly_hills_biome: biome_id("minecraft:windswept_gravelly_hills"),
        }
    }

    #[inline]
    fn is_dirt_like(&self, s: u32) -> bool {
        s == self.dirt
            || s == self.grass_block
            || s == self.podzol
            || s == self.coarse_dirt
            || s == self.mycelium
            || s == self.rooted_dirt
            || s == self.moss_block
            || s == self.mud
            || s == st("minecraft:farmland")
            || s == st("minecraft:muddy_mangrove_roots")
            || s == st("minecraft:pale_moss_block")
    }

    /// Matches `minecraft:soil_beneath_tree`: replaces any block NOT in
    /// `#minecraft:cannot_replace_below_tree_trunk` (`dirt`, `coarse_dirt`, `rooted_dirt`,
    /// `mud`, `moss_block`, `podzol`) with `dirt`.
    #[inline]
    fn is_soil_to_convert(&self, s: u32) -> bool {
        s != self.dirt
            && s != self.coarse_dirt
            && s != self.rooted_dirt
            && s != self.mud
            && s != self.moss_block
            && s != self.podzol
    }

    #[inline]
    fn is_leaves(&self, s: u32) -> bool {
        self.dark_oak_leaves.contains(&s)
            || self.oak_leaves.contains(&s)
            || self.birch_leaves.contains(&s)
    }

    #[inline]
    fn is_leaf_litter(&self, s: u32) -> bool {
        self.leaf_litter_1_4.contains(&s)
    }

    #[inline]
    fn is_log(&self, s: u32) -> bool {
        s == self.dark_oak_log
            || s == self.oak_log
            || s == self.oak_log_x
            || s == self.oak_log_z
            || s == self.birch_log
            || s == self.birch_log_x
            || s == self.birch_log_z
    }

    #[inline]
    fn is_wildflowers(&self, s: u32) -> bool {
        self.wildflowers.contains(&s)
    }

    #[inline]
    fn is_non_solid_decor(&self, s: u32) -> bool {
        self.is_leaf_litter(s)
            || self.is_wildflowers(s)
            || s == self.bush
            || s == self.seagrass
            || s == self.tall_seagrass_lower
            || s == self.tall_seagrass_upper
            || s == self.poppy
            || s == self.dandelion
            || s == self.lily_of_the_valley
            || self.tall_flowers.iter().any(|&(lo, hi)| s == lo || s == hi)
            || s == self.red_mushroom
            || s == self.brown_mushroom
            || s == self.vine_up
            || s == self.vine_east
            || s == self.vine_west
            || s == self.vine_south
            || s == self.vine_north
    }

    #[inline]
    fn is_replaceable_by_trees(&self, b: &LushBlocks, s: u32) -> bool {
        b.is_air(s) || replaceable_by_trees_state(s)
    }

    #[inline]
    fn is_free_for_trunk(&self, b: &LushBlocks, s: u32) -> bool {
        self.is_replaceable_by_trees(b, s) || self.is_log(s)
    }

    #[inline]
    fn leaf_distance(&self, s: u32) -> Option<u8> {
        if let Some(i) = self.dark_oak_leaves.iter().position(|&id| id == s) {
            return Some((i + 1) as u8);
        }
        if let Some(i) = self.oak_leaves.iter().position(|&id| id == s) {
            return Some((i + 1) as u8);
        }
        if let Some(i) = self.birch_leaves.iter().position(|&id| id == s) {
            return Some((i + 1) as u8);
        }
        None
    }

    #[inline]
    fn optional_distance_at(&self, s: u32) -> Option<u8> {
        if self.is_log(s) {
            Some(0)
        } else {
            self.leaf_distance(s)
        }
    }

    #[inline]
    fn leaf_with_distance(&self, s: u32, dist: usize) -> Option<u32> {
        let idx = dist.saturating_sub(1).min(6);
        if self.dark_oak_leaves.contains(&s) {
            Some(self.dark_oak_leaves[idx])
        } else if self.oak_leaves.contains(&s) {
            Some(self.oak_leaves[idx])
        } else if self.birch_leaves.contains(&s) {
            Some(self.birch_leaves[idx])
        } else {
            None
        }
    }
}

impl<'a> OwGrid<'a> {
    /// Live `WORLD_SURFACE`: `y + 1` of highest non-air block.
    fn world_surface_y(&self, wx: i32, wz: i32, b: &LushBlocks) -> i32 {
        for y in (self.min_y..=self.max_y).rev() {
            if !b.is_air(self.get(wx, y, wz)) {
                return y + 1;
            }
        }
        self.min_y
    }

    /// Cached `WORLD_SURFACE_WG` (from before step 9 features).
    fn world_surface_wg_y(&self, wx: i32, wz: i32, _b: &LushBlocks) -> i32 {
        let side = self.dim * 16;
        let gx = wx - self.min_cx * 16;
        let gz = wz - self.min_cz * 16;
        if (0..side).contains(&gx) && (0..side).contains(&gz) {
            self.world_surface_wg[(gz as usize) * (side as usize) + (gx as usize)]
        } else {
            self.min_y
        }
    }

    /// `OCEAN_FLOOR`: `y + 1` of highest motion-blocking non-fluid block (terrain + logs + leaves).
    fn ocean_floor_y(&self, wx: i32, wz: i32, b: &LushBlocks, tb: &TreeBlocks) -> i32 {
        let regs = GameRegistries::global();
        for y in (self.min_y..=self.max_y).rev() {
            let s = self.get(wx, y, wz);
            if !b.is_air(s)
                && !regs.is_fluid_state(s)
                && !tb.is_non_solid_decor(s)
                && !b.non_solid_plants.contains(&s)
            {
                return y + 1;
            }
        }
        self.min_y
    }

    /// `MOTION_BLOCKING`: `y + 1` of highest motion-blocking or fluid block.
    fn motion_blocking_y(&self, wx: i32, wz: i32, b: &LushBlocks, tb: &TreeBlocks) -> i32 {
        for y in (self.min_y..=self.max_y).rev() {
            let s = self.get(wx, y, wz);
            if !b.is_air(s) && !tb.is_non_solid_decor(s) && !b.non_solid_plants.contains(&s) {
                return y + 1;
            }
        }
        self.min_y
    }

    /// `MOTION_BLOCKING_NO_LEAVES`: `y + 1` of highest solid/fluid non-leaves block.
    fn motion_blocking_no_leaves_y(
        &self,
        wx: i32,
        wz: i32,
        b: &LushBlocks,
        tb: &TreeBlocks,
    ) -> i32 {
        for y in (self.min_y..=self.max_y).rev() {
            let s = self.get(wx, y, wz);
            if !b.is_air(s)
                && !tb.is_leaves(s)
                && !tb.is_non_solid_decor(s)
                && !b.non_solid_plants.contains(&s)
            {
                return y + 1;
            }
        }
        self.min_y
    }
}

#[inline]
fn has_patch_bush_biome(present: &BiomeMask, tb: &TreeBlocks) -> bool {
    present.contains(tb.forest_biome)
        || present.contains(tb.birch_forest_biome)
        || present.contains(tb.plains_biome)
        || present.contains(tb.river_biome)
        || present.contains(tb.frozen_river_biome)
        || present.contains(tb.old_growth_birch_forest_biome)
        || present.contains(tb.windswept_forest_biome)
        || present.contains(tb.windswept_hills_biome)
        || present.contains(tb.windswept_gravelly_hills_biome)
}

fn is_patch_bush_biome(bid: u32, tb: &TreeBlocks) -> bool {
    bid == tb.forest_biome
        || bid == tb.birch_forest_biome
        || bid == tb.plains_biome
        || bid == tb.river_biome
        || bid == tb.frozen_river_biome
        || bid == tb.old_growth_birch_forest_biome
        || bid == tb.windswept_forest_biome
        || bid == tb.windswept_hills_biome
        || bid == tb.windswept_gravelly_hills_biome
}

fn place_dark_forest_vegetation(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    tb: &TreeBlocks,
    x: i32,
    y: i32,
    z: i32,
) {
    // RandomSelector order from dark_forest_vegetation.json:
    // 0.025 huge_brown_mushroom
    // 0.05  huge_red_mushroom
    // 0.6666667 dark_oak_leaf_litter
    // 0.0025 fallen_birch_tree
    // 0.2   birch_leaf_litter
    // 0.0125 fallen_oak_tree
    // 0.1   fancy_oak_leaf_litter
    // default oak_leaf_litter
    if rng.next_f32() < 0.025_f32 {
        place_huge_brown_mushroom(world, rng, b, tb, x, y, z);
    } else if rng.next_f32() < 0.05_f32 {
        place_huge_red_mushroom(world, rng, b, tb, x, y, z);
    } else if rng.next_f32() < 0.6666667_f32 {
        if tb.is_dirt_like(world.get(x, y - 1, z)) {
            place_dark_oak_tree(world, rng, b, tb, x, y, z);
        }
    } else if rng.next_f32() < 0.0025_f32 {
        if tb.is_dirt_like(world.get(x, y - 1, z)) {
            place_fallen_tree(world, rng, b, tb, x, y, z, false);
        }
    } else if rng.next_f32() < 0.2_f32 {
        if tb.is_dirt_like(world.get(x, y - 1, z)) {
            place_simple_tree(
                world,
                rng,
                b,
                tb,
                x,
                y,
                z,
                5,
                2,
                tb.birch_log,
                tb.birch_leaves[6],
                true,
                false,
            );
        }
    } else if rng.next_f32() < 0.0125_f32 {
        if tb.is_dirt_like(world.get(x, y - 1, z)) {
            place_fallen_tree(world, rng, b, tb, x, y, z, true);
        }
    } else if rng.next_f32() < 0.1_f32 {
        if tb.is_dirt_like(world.get(x, y - 1, z)) {
            place_fancy_oak_tree(world, rng, b, tb, x, y, z, true, false);
        }
    } else if tb.is_dirt_like(world.get(x, y - 1, z)) {
        place_simple_tree(
            world,
            rng,
            b,
            tb,
            x,
            y,
            z,
            4,
            2,
            tb.oak_log,
            tb.oak_leaves[6],
            true,
            false,
        );
    }
}

fn place_forest_tree(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    tb: &TreeBlocks,
    x: i32,
    y: i32,
    z: i32,
) {
    // RandomSelector order from trees_birch_and_oak_leaf_litter.json:
    // 0.0025 fallen_birch_tree
    // 0.2    birch_bees_0002_leaf_litter
    // 0.1    fancy_oak_bees_0002_leaf_litter
    // 0.0125 fallen_oak_tree
    // default oak_bees_0002_leaf_litter
    if rng.next_f32() < 0.0025_f32 {
        if tb.is_dirt_like(world.get(x, y - 1, z)) {
            place_fallen_tree(world, rng, b, tb, x, y, z, false);
        }
    } else if rng.next_f32() < 0.2_f32 {
        if tb.is_dirt_like(world.get(x, y - 1, z)) {
            place_simple_tree(
                world,
                rng,
                b,
                tb,
                x,
                y,
                z,
                5,
                2,
                tb.birch_log,
                tb.birch_leaves[6],
                true,
                true,
            );
        }
    } else if rng.next_f32() < 0.1_f32 {
        if tb.is_dirt_like(world.get(x, y - 1, z)) {
            place_fancy_oak_tree(world, rng, b, tb, x, y, z, true, true);
        }
    } else if rng.next_f32() < 0.0125_f32 {
        if tb.is_dirt_like(world.get(x, y - 1, z)) {
            place_fallen_tree(world, rng, b, tb, x, y, z, true);
        }
    } else if tb.is_dirt_like(world.get(x, y - 1, z)) {
        place_simple_tree(
            world,
            rng,
            b,
            tb,
            x,
            y,
            z,
            4,
            2,
            tb.oak_log,
            tb.oak_leaves[6],
            true,
            true,
        );
    }
}

fn place_birch_tree(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    tb: &TreeBlocks,
    x: i32,
    y: i32,
    z: i32,
) {
    // Configured `trees_birch`: RandomSelector(chance 0.0125 fallen_birch_tree) ->
    // default `birch_bees_0002` (StraightTrunkPlacer(5, 2, 0), BlobFoliagePlacer(2, 0, 3),
    // beehive decorator only).
    if rng.next_f32() < 0.0125_f32 {
        place_fallen_tree(world, rng, b, tb, x, y, z, false);
    } else {
        place_simple_tree(
            world,
            rng,
            b,
            tb,
            x,
            y,
            z,
            5,
            2,
            tb.birch_log,
            tb.birch_leaves[6],
            false,
            true,
        );
    }
}

fn place_huge_red_mushroom(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    tb: &TreeBlocks,
    ox: i32,
    oy: i32,
    oz: i32,
) {
    let mut tree_height = rng.next_u32_bounded(3) as i32 + 4;
    if rng.next_u32_bounded(12) == 0 {
        tree_height *= 2;
    }
    if oy < world.min_y + 1 || oy + tree_height + 1 > world.max_y {
        return;
    }
    if !tb.is_dirt_like(world.get(ox, oy - 1, oz)) {
        return;
    }
    for dy in 0..=tree_height {
        let r = if dy >= tree_height - 3 { 2 } else { 0 };
        for dx in -r..=r {
            for dz in -r..=r {
                let s = world.get(ox + dx, oy + dy, oz + dz);
                if !b.is_air(s) && !tb.is_leaves(s) {
                    return;
                }
            }
        }
    }
    let foliage_radius = 2;
    for dy in (tree_height - 3)..=tree_height {
        let radius = if dy < tree_height {
            foliage_radius
        } else {
            foliage_radius - 1
        };
        let center = foliage_radius - 2;
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                let x_edge = dx == -radius || dx == radius;
                let z_edge = dz == -radius || dz == radius;
                if dy >= tree_height || x_edge != z_edge {
                    let px = ox + dx;
                    let py = oy + dy;
                    let pz = oz + dz;
                    let cur = world.get(px, py, pz);
                    if b.is_air(cur) || tb.is_leaves(cur) || tb.is_leaf_litter(cur) {
                        let mask = (usize::from(dy >= tree_height - 1) << 4)
                            | (usize::from(dx < -center) << 3)
                            | (usize::from(dx > center) << 2)
                            | (usize::from(dz < -center) << 1)
                            | usize::from(dz > center);
                        world.set(px, py, pz, tb.red_mushroom_cap[mask]);
                    }
                }
            }
        }
    }
    for dy in 0..tree_height {
        let cur = world.get(ox, oy + dy, oz);
        if b.is_air(cur) || tb.is_leaves(cur) || tb.is_leaf_litter(cur) {
            world.set(ox, oy + dy, oz, tb.mushroom_stem);
        }
    }
}

fn place_huge_brown_mushroom(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    tb: &TreeBlocks,
    ox: i32,
    oy: i32,
    oz: i32,
) {
    let mut tree_height = rng.next_u32_bounded(3) as i32 + 4;
    if rng.next_u32_bounded(12) == 0 {
        tree_height *= 2;
    }
    if oy < world.min_y + 1 || oy + tree_height + 1 > world.max_y {
        return;
    }
    if !tb.is_dirt_like(world.get(ox, oy - 1, oz)) {
        return;
    }
    let foliage_radius = 3;
    for dy in 0..=tree_height {
        let r = if dy <= 3 { 0 } else { foliage_radius };
        for dx in -r..=r {
            for dz in -r..=r {
                let s = world.get(ox + dx, oy + dy, oz + dz);
                if !b.is_air(s) && !tb.is_leaves(s) {
                    return;
                }
            }
        }
    }
    for dx in -foliage_radius..=foliage_radius {
        for dz in -foliage_radius..=foliage_radius {
            let min_x = dx == -foliage_radius;
            let max_x = dx == foliage_radius;
            let min_z = dz == -foliage_radius;
            let max_z = dz == foliage_radius;
            let x_edge = min_x || max_x;
            let z_edge = min_z || max_z;
            if !x_edge || !z_edge {
                let px = ox + dx;
                let py = oy + tree_height;
                let pz = oz + dz;
                let cur = world.get(px, py, pz);
                if b.is_air(cur) || tb.is_leaves(cur) || tb.is_leaf_litter(cur) {
                    let west = min_x || (z_edge && dx == 1 - foliage_radius);
                    let east = max_x || (z_edge && dx == foliage_radius - 1);
                    let north = min_z || (x_edge && dz == 1 - foliage_radius);
                    let south = max_z || (x_edge && dz == foliage_radius - 1);
                    let mask = (usize::from(west) << 3)
                        | (usize::from(east) << 2)
                        | (usize::from(north) << 1)
                        | usize::from(south);
                    world.set(px, py, pz, tb.brown_mushroom_cap[mask]);
                }
            }
        }
    }
    for dy in 0..tree_height {
        let cur = world.get(ox, oy + dy, oz);
        if b.is_air(cur) || tb.is_leaves(cur) || tb.is_leaf_litter(cur) {
            world.set(ox, oy + dy, oz, tb.mushroom_stem);
        }
    }
}

fn update_tree_leaves(
    world: &mut OwGrid<'_>,
    tb: &TreeBlocks,
    logs: &[(i32, i32, i32)],
    foliage: &[(i32, i32, i32)],
    decorations: &[(i32, i32, i32)],
) {
    if logs.is_empty() && foliage.is_empty() {
        return;
    }
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut min_z = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    let mut max_z = i32::MIN;
    for &(x, y, z) in logs.iter().chain(foliage.iter()).chain(decorations.iter()) {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        min_z = min_z.min(z);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
        max_z = max_z.max(z);
    }
    let sx = (max_x - min_x + 1) as usize;
    let sy = (max_y - min_y + 1) as usize;
    let sz = (max_z - min_z + 1) as usize;
    let mut visited = vec![false; sx * sy * sz];
    for &(x, y, z) in decorations {
        let idx = ((y - min_y) as usize * sz + (z - min_z) as usize) * sx + (x - min_x) as usize;
        visited[idx] = true;
    }
    let mut trunk_set = JavaBlockPosSet::new();
    for &p in logs {
        trunk_set.insert(p);
    }
    let mut buckets: [JavaBlockPosSet; 7] = std::array::from_fn(|_| JavaBlockPosSet::new());
    for p in trunk_set.iter() {
        buckets[0].insert(p);
    }
    const DIRS: [(i32, i32, i32); 6] = [
        (0, -1, 0),
        (0, 1, 0),
        (0, 0, -1),
        (0, 0, 1),
        (-1, 0, 0),
        (1, 0, 0),
    ];
    let mut smallest_d = 0usize;
    loop {
        while smallest_d < 7 && buckets[smallest_d].is_empty() {
            smallest_d += 1;
        }
        if smallest_d >= 7 {
            break;
        }
        // Vanilla TreeFeature.updateLeaves pops in java.util.HashSet iteration order and does NOT
        // skip already-visited positions when popping (only when pushing neighbors).
        let (x, y, z) = buckets[smallest_d].pop_first().unwrap();
        let idx = ((y - min_y) as usize * sz + (z - min_z) as usize) * sx + (x - min_x) as usize;
        if smallest_d > 0 {
            let cur = world.get(x, y, z);
            if let Some(updated) = tb.leaf_with_distance(cur, smallest_d) {
                world.set(x, y, z, updated);
            }
        }
        visited[idx] = true;
        for (dx, dy, dz) in DIRS {
            let nx = x + dx;
            let ny = y + dy;
            let nz = z + dz;
            if nx < min_x || nx > max_x || ny < min_y || ny > max_y || nz < min_z || nz > max_z {
                continue;
            }
            let nidx =
                ((ny - min_y) as usize * sz + (nz - min_z) as usize) * sx + (nx - min_x) as usize;
            if visited[nidx] {
                continue;
            }
            let cur = world.get(nx, ny, nz);
            if let Some(cur_d) = tb.optional_distance_at(cur) {
                let new_d = (cur_d as usize).min(smallest_d + 1);
                if new_d < 7 {
                    buckets[new_d].insert((nx, ny, nz));
                    smallest_d = smallest_d.min(new_d);
                }
            }
        }
    }
}

fn apply_leaf_litter_decorators(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    tb: &TreeBlocks,
    logs: &[(i32, i32, i32)],
) -> Vec<(i32, i32, i32)> {
    let mut decors = Vec::new();
    if logs.is_empty() {
        return decors;
    }
    let min_y = logs.iter().map(|p| p.1).min().unwrap();
    let mut min_x = i32::MAX;
    let mut max_x = i32::MIN;
    let mut min_z = i32::MAX;
    let mut max_z = i32::MIN;
    for &(x, y, z) in logs {
        if y == min_y {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_z = min_z.min(z);
            max_z = max_z.max(z);
        }
    }
    // Decorator 1: tries=96, radius=4, height=2, segments 1..3
    for _ in 0..96 {
        let px = next_inclusive(rng, min_x - 4, max_x + 4);
        let py = next_inclusive(rng, min_y - 2, min_y + 2);
        let pz = next_inclusive(rng, min_z - 4, max_z + 4);
        let above_y = py + 1;
        if b.is_air(world.get(px, above_y, pz))
            && b.is_solid(world.get(px, py, pz))
            && !tb.is_leaves(world.get(px, py, pz))
            && !tb.is_non_solid_decor(world.get(px, py, pz))
            && world.motion_blocking_no_leaves_y(px, pz, b, tb) <= above_y
        {
            let ll = tb.leaf_litter_1_3[rng.next_u32_bounded(12) as usize];
            world.set(px, above_y, pz, ll);
            decors.push((px, above_y, pz));
        }
    }
    // Decorator 2: tries=150, radius=2, height=2, segments 1..4
    for _ in 0..150 {
        let px = next_inclusive(rng, min_x - 2, max_x + 2);
        let py = next_inclusive(rng, min_y - 2, min_y + 2);
        let pz = next_inclusive(rng, min_z - 2, max_z + 2);
        let above_y = py + 1;
        if b.is_air(world.get(px, above_y, pz))
            && b.is_solid(world.get(px, py, pz))
            && !tb.is_leaves(world.get(px, py, pz))
            && !tb.is_non_solid_decor(world.get(px, py, pz))
            && world.motion_blocking_no_leaves_y(px, pz, b, tb) <= above_y
        {
            let ll = tb.leaf_litter_1_4[rng.next_u32_bounded(16) as usize];
            world.set(px, above_y, pz, ll);
            decors.push((px, above_y, pz));
        }
    }
    decors
}

fn place_dark_oak_tree(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    tb: &TreeBlocks,
    ox: i32,
    oy: i32,
    oz: i32,
) {
    // DarkOakTrunkPlacer(6, 2, 1): treeHeight = 6 + nextInt(3) + nextInt(2)
    let tree_height = 6 + rng.next_u32_bounded(3) as i32 + rng.next_u32_bounded(2) as i32;
    if oy < world.min_y + 1 || oy + tree_height + 1 > world.max_y + 1 {
        return;
    }
    // ThreeLayersFeatureSize(limit=1, upper_limit=1, lower=0, middle=1, upper=2)
    for dy in 0..=(tree_height + 1) {
        let r = if dy < 1 {
            0
        } else if dy >= tree_height - 1 {
            2
        } else {
            1
        };
        for dx in -r..=r {
            for dz in -r..=r {
                if !tb.is_free_for_trunk(b, world.get(ox + dx, oy + dy, oz + dz)) {
                    return;
                }
            }
        }
    }

    let mut logs = Vec::new();
    let mut foliage = Vec::new();

    // placeBelowTrunkBlock on 2x2 footprint (calls trunkSetter, so adds to logs!)
    for (bx, bz) in [(ox, oz), (ox + 1, oz), (ox, oz + 1), (ox + 1, oz + 1)] {
        if tb.is_soil_to_convert(world.get(bx, oy - 1, bz)) {
            world.set(bx, oy - 1, bz, tb.dirt);
            logs.push((bx, oy - 1, bz));
        }
    }

    // Horizontal direction: NORTH(0,-1), EAST(1,0), SOUTH(0,1), WEST(-1,0)
    const HDIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];
    let (ldx, ldz) = HDIRS[rng.next_u32_bounded(4) as usize];
    let lean_height = tree_height - rng.next_u32_bounded(4) as i32;
    let mut lean_steps = 2 - rng.next_u32_bounded(3) as i32;
    let mut tx = ox;
    let mut tz = oz;
    let ey = oy + tree_height - 1;

    let place_log =
        |world: &mut OwGrid<'_>, x: i32, y: i32, z: i32, logs: &mut Vec<(i32, i32, i32)>| {
            if tb.is_replaceable_by_trees(b, world.get(x, y, z)) {
                world.set(x, y, z, tb.dark_oak_log);
                logs.push((x, y, z));
            }
        };

    for dy in 0..tree_height {
        if dy >= lean_height && lean_steps > 0 {
            tx += ldx;
            tz += ldz;
            lean_steps -= 1;
        }
        let yy = oy + dy;
        let cur = world.get(tx, yy, tz);
        if b.is_air(cur) || tb.is_leaves(cur) {
            place_log(world, tx, yy, tz, &mut logs);
            place_log(world, tx + 1, yy, tz, &mut logs);
            place_log(world, tx, yy, tz + 1, &mut logs);
            place_log(world, tx + 1, yy, tz + 1, &mut logs);
        }
    }

    let mut attachments = vec![(tx, ey, tz, true)];
    for dx in -1..=2 {
        for dz in -1..=2 {
            if (!(0..=1).contains(&dx) || !(0..=1).contains(&dz)) && rng.next_u32_bounded(3) == 0 {
                let length = rng.next_u32_bounded(3) as i32 + 2;
                for branch_y in 0..length {
                    place_log(world, ox + dx, ey - branch_y - 1, oz + dz, &mut logs);
                }
                attachments.push((ox + dx, ey, oz + dz, false));
            }
        }
    }

    let leaf_st = tb.dark_oak_leaves[6];
    let mut place_row = |world: &mut OwGrid<'_>,
                         ax: i32,
                         ay: i32,
                         az: i32,
                         r: i32,
                         y_off: i32,
                         double_trunk: bool| {
        let extra = i32::from(double_trunk);
        for dx in -r..=(r + extra) {
            for dz in -r..=(r + extra) {
                let skip_signed =
                    y_off == 0 && double_trunk && (dx == -r || dx >= r) && (dz == -r || dz >= r);
                let min_dx = if double_trunk {
                    dx.abs().min((dx - 1).abs())
                } else {
                    dx.abs()
                };
                let min_dz = if double_trunk {
                    dz.abs().min((dz - 1).abs())
                } else {
                    dz.abs()
                };
                let skip = skip_signed
                    || if y_off == -1 && !double_trunk {
                        min_dx == r && min_dz == r
                    } else {
                        y_off == 1 && min_dx + min_dz > r * 2 - 2
                    };
                if !skip {
                    let px = ax + dx;
                    let py = ay + y_off;
                    let pz = az + dz;
                    let cur = world.get(px, py, pz);
                    if b.is_air(cur) || tb.is_replaceable_by_trees(b, cur) {
                        world.set(px, py, pz, leaf_st);
                        foliage.push((px, py, pz));
                    }
                }
            }
        }
    };

    for (ax, ay, az, double_trunk) in attachments {
        if double_trunk {
            place_row(world, ax, ay, az, 2, -1, true);
            place_row(world, ax, ay, az, 3, 0, true);
            place_row(world, ax, ay, az, 2, 1, true);
            if rng.next_bool() {
                place_row(world, ax, ay, az, 0, 2, true);
            }
        } else {
            place_row(world, ax, ay, az, 2, -1, false);
            place_row(world, ax, ay, az, 1, 0, false);
        }
    }

    let decors = apply_leaf_litter_decorators(world, rng, b, tb, &logs);
    update_tree_leaves(world, tb, &logs, &foliage, &decors);
}

#[allow(clippy::too_many_arguments)]
fn place_simple_tree(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    tb: &TreeBlocks,
    ox: i32,
    oy: i32,
    oz: i32,
    base_height: i32,
    height_rand_a: u32,
    log_state: u32,
    leaf_state: u32,
    with_leaf_litter: bool,
    with_bees: bool,
) {
    // StraightTrunkPlacer(baseHeight, heightRandA, 0): still calls nextInt(heightRandB + 1) = nextInt(1)!
    let tree_height = base_height
        + rng.next_u32_bounded(height_rand_a + 1) as i32
        + rng.next_u32_bounded(1) as i32;
    if oy < world.min_y + 1 || oy + tree_height + 1 > world.max_y + 1 {
        return;
    }
    // TwoLayersFeatureSize(limit=1, lower=0, upper=1)
    for dy in 0..=(tree_height + 1) {
        let r = if dy < 1 { 0 } else { 1 };
        for dx in -r..=r {
            for dz in -r..=r {
                if !tb.is_free_for_trunk(b, world.get(ox + dx, oy + dy, oz + dz)) {
                    return;
                }
            }
        }
    }

    let mut logs = Vec::new();
    let mut foliage = Vec::new();
    if tb.is_soil_to_convert(world.get(ox, oy - 1, oz)) {
        world.set(ox, oy - 1, oz, tb.dirt);
        logs.push((ox, oy - 1, oz));
    }
    for dy in 0..tree_height {
        if tb.is_replaceable_by_trees(b, world.get(ox, oy + dy, oz)) {
            world.set(ox, oy + dy, oz, log_state);
            logs.push((ox, oy + dy, oz));
        }
    }

    // BlobFoliagePlacer(radius=2, offset=0, height=3) at origin.above(treeHeight)
    let ay = oy + tree_height;
    for yo in (-3i32..=0i32).rev() {
        let r: i32 = (2 - 1 - yo / 2).max(0);
        for dx in -r..=r {
            for dz in -r..=r {
                let adx = dx.abs();
                let adz = dz.abs();
                let skip = adx == r && adz == r && (rng.next_u32_bounded(2) == 0 || yo == 0);
                if !skip {
                    let px = ox + dx;
                    let py = ay + yo;
                    let pz = oz + dz;
                    let cur = world.get(px, py, pz);
                    if b.is_air(cur) || tb.is_replaceable_by_trees(b, cur) {
                        world.set(px, py, pz, leaf_state);
                        foliage.push((px, py, pz));
                    }
                }
            }
        }
    }

    if with_bees {
        let _ = rng.next_f32();
    }
    let decors = if with_leaf_litter {
        apply_leaf_litter_decorators(world, rng, b, tb, &logs)
    } else {
        Vec::new()
    };
    update_tree_leaves(world, tb, &logs, &foliage, &decors);
}

#[allow(clippy::too_many_arguments)]
fn place_fancy_oak_tree(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    tb: &TreeBlocks,
    ox: i32,
    oy: i32,
    oz: i32,
    with_leaf_litter: bool,
    with_bees: bool,
) {
    // FancyTrunkPlacer(3, 11, 0): treeHeight = 3 + nextInt(12) + nextInt(1)
    let tree_height = 3 + rng.next_u32_bounded(12) as i32 + rng.next_u32_bounded(1) as i32;
    if oy < world.min_y + 1 || oy + tree_height + 1 > world.max_y + 1 {
        return;
    }
    // TwoLayersFeatureSize(limit=0, lower=0, upper=0, min_clipped_height=4)
    let mut clipped = tree_height;
    for dy in 0..=(tree_height + 1) {
        if !tb.is_free_for_trunk(b, world.get(ox, oy + dy, oz)) {
            clipped = dy - 2;
            break;
        }
    }
    if clipped < tree_height && clipped < 4 {
        return;
    }

    let mut logs = Vec::new();
    let mut foliage = Vec::new();
    let height = clipped + 2;
    let trunk_height = (f64::from(height) * 0.618).floor() as i32;
    if tb.is_soil_to_convert(world.get(ox, oy - 1, oz)) {
        world.set(ox, oy - 1, oz, tb.dirt);
        logs.push((ox, oy - 1, oz));
    }

    let clusters_per_y = (1.382 + (f64::from(height) / 13.0).powi(2))
        .floor()
        .min(1.0) as i32;
    let trunk_top = oy + trunk_height;
    let mut rel_y = height - 5;
    let mut foliage_coords: Vec<((i32, i32, i32), i32)> = vec![((ox, oy + rel_y, oz), trunk_top)];

    let tree_shape = |h: i32, y: i32| -> f32 {
        if (y as f32) < (h as f32) * 0.3_f32 {
            return -1.0;
        }
        let radius = (h as f32) / 2.0_f32;
        let adj = radius - (y as f32);
        let dist = if adj == 0.0 {
            radius
        } else if adj.abs() >= radius {
            return 0.0;
        } else {
            (radius * radius - adj * adj).sqrt()
        };
        dist * 0.5_f32
    };

    let make_limb = |world: &mut OwGrid<'_>,
                     start: (i32, i32, i32),
                     end: (i32, i32, i32),
                     do_place: bool,
                     logs: &mut Vec<(i32, i32, i32)>|
     -> bool {
        if !do_place && start == end {
            return true;
        }
        let dx_i = end.0 - start.0;
        let dy_i = end.1 - start.1;
        let dz_i = end.2 - start.2;
        let steps = dx_i.abs().max(dy_i.abs()).max(dz_i.abs());
        if steps == 0 {
            return true;
        }
        let dx = (dx_i as f32) / (steps as f32);
        let dy = (dy_i as f32) / (steps as f32);
        let dz = (dz_i as f32) / (steps as f32);
        for i in 0..=steps {
            let px = start.0 + (0.5_f32 + (i as f32) * dx).floor() as i32;
            let py = start.1 + (0.5_f32 + (i as f32) * dy).floor() as i32;
            let pz = start.2 + (0.5_f32 + (i as f32) * dz).floor() as i32;
            if do_place {
                if tb.is_replaceable_by_trees(b, world.get(px, py, pz)) {
                    let xd = (px - start.0).abs();
                    let zd = (pz - start.2).abs();
                    let maxd = xd.max(zd);
                    let log_st = if maxd > 0 {
                        if xd == maxd {
                            tb.oak_log_x
                        } else {
                            tb.oak_log_z
                        }
                    } else {
                        tb.oak_log
                    };
                    world.set(px, py, pz, log_st);
                    logs.push((px, py, pz));
                }
            } else if !tb.is_free_for_trunk(b, world.get(px, py, pz)) {
                return false;
            }
        }
        true
    };

    while rel_y >= 0 {
        let shape = tree_shape(height, rel_y);
        if shape >= 0.0 {
            for _ in 0..clusters_per_y {
                let radius = f64::from(shape) * (f64::from(rng.next_f32()) + 0.328);
                let angle = f64::from(rng.next_f32()) * 2.0 * std::f64::consts::PI;
                let x = (radius * angle.sin() + 0.5).floor() as i32;
                let z = (radius * angle.cos() + 0.5).floor() as i32;
                let check_start = (ox + x, oy + rel_y - 1, oz + z);
                let check_end = (check_start.0, check_start.1 + 5, check_start.2);
                if make_limb(world, check_start, check_end, false, &mut logs) {
                    let dx = ox - check_start.0;
                    let dz = oz - check_start.2;
                    let branch_h =
                        f64::from(check_start.1) - f64::from(dx * dx + dz * dz).sqrt() * 0.381;
                    let branch_top = if branch_h > f64::from(trunk_top) {
                        trunk_top
                    } else {
                        branch_h as i32
                    };
                    let check_base = (ox, branch_top, oz);
                    if make_limb(world, check_base, check_start, false, &mut logs) {
                        foliage_coords.push((check_start, branch_top));
                    }
                }
            }
        }
        rel_y -= 1;
    }

    make_limb(
        world,
        (ox, oy, oz),
        (ox, oy + trunk_height, oz),
        true,
        &mut logs,
    );
    for &(att, branch_base) in &foliage_coords {
        let base_pos = (ox, branch_base, oz);
        if base_pos != att && f64::from(branch_base - oy) >= f64::from(height) * 0.2 {
            make_limb(world, base_pos, att, true, &mut logs);
        }
    }

    // FancyFoliagePlacer(radius=2, offset=4, height=4)
    let leaf_st = tb.oak_leaves[6];
    for &(att, branch_base) in &foliage_coords {
        if f64::from(branch_base - oy) < f64::from(height) * 0.2 {
            continue;
        }
        for yo in (0i32..=4i32).rev() {
            let r: i32 = 2 + i32::from(yo != 4 && yo != 0);
            let r2 = (r * r) as f32;
            for dx in -r..=r {
                for dz in -r..=r {
                    let fx = (dx.abs() as f32) + 0.5;
                    let fz = (dz.abs() as f32) + 0.5;
                    if fx * fx + fz * fz <= r2 {
                        let px = att.0 + dx;
                        let py = att.1 + yo;
                        let pz = att.2 + dz;
                        let cur = world.get(px, py, pz);
                        if b.is_air(cur) || tb.is_replaceable_by_trees(b, cur) {
                            world.set(px, py, pz, leaf_st);
                            foliage.push((px, py, pz));
                        }
                    }
                }
            }
        }
    }

    if with_bees {
        let _ = rng.next_f32();
    }
    let decors = if with_leaf_litter {
        apply_leaf_litter_decorators(world, rng, b, tb, &logs)
    } else {
        Vec::new()
    };
    update_tree_leaves(world, tb, &logs, &foliage, &decors);
}

fn place_fallen_tree(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    tb: &TreeBlocks,
    ox: i32,
    oy: i32,
    oz: i32,
    is_oak: bool,
) {
    let (log_y, log_x, log_z, min_len, max_len) = if is_oak {
        (tb.oak_log, tb.oak_log_x, tb.oak_log_z, 4, 7)
    } else {
        (tb.birch_log, tb.birch_log_x, tb.birch_log_z, 5, 8)
    };
    // Place stump
    world.set(ox, oy, oz, log_y);
    if is_oak {
        // TrunkVineDecorator on stump (W, E, N, S)
        if rng.next_u32_bounded(3) > 0 && b.is_air(world.get(ox - 1, oy, oz)) {
            world.set(ox - 1, oy, oz, tb.vine_east);
        }
        if rng.next_u32_bounded(3) > 0 && b.is_air(world.get(ox + 1, oy, oz)) {
            world.set(ox + 1, oy, oz, tb.vine_west);
        }
        if rng.next_u32_bounded(3) > 0 && b.is_air(world.get(ox, oy, oz - 1)) {
            world.set(ox, oy, oz - 1, tb.vine_south);
        }
        if rng.next_u32_bounded(3) > 0 && b.is_air(world.get(ox, oy, oz + 1)) {
            world.set(ox, oy, oz + 1, tb.vine_north);
        }
    }

    const HDIRS: [(i32, i32, bool); 4] = [
        (0, -1, false), // NORTH -> Z
        (1, 0, true),   // EAST  -> X
        (0, 1, false),  // SOUTH -> Z
        (-1, 0, true),  // WEST  -> X
    ];
    let (dx, dz, is_x) = HDIRS[rng.next_u32_bounded(4) as usize];
    let log_len = next_inclusive(rng, min_len, max_len) - 2;
    let dist = 2 + rng.next_u32_bounded(2) as i32;
    let is_sturdy = |world: &OwGrid<'_>, x: i32, y: i32, z: i32| -> bool {
        let s = world.get(x, y, z);
        b.is_solid(s) && !tb.is_leaves(s) && !tb.is_non_solid_decor(s)
    };
    let mut lx = ox + dx * dist;
    let mut ly = oy + 1;
    let mut lz = oz + dz * dist;
    for _ in 0..6 {
        if tb.is_replaceable_by_trees(b, world.get(lx, ly, lz)) && is_sturdy(world, lx, ly - 1, lz)
        {
            break;
        }
        ly -= 1;
    }

    // canPlaceEntireFallenLog
    let mut gap = 0;
    for i in 0..log_len {
        let px = lx + dx * i;
        let pz = lz + dz * i;
        if !tb.is_replaceable_by_trees(b, world.get(px, ly, pz)) {
            return;
        }
        if !is_sturdy(world, px, ly - 1, pz) {
            gap += 1;
            if gap > 2 {
                return;
            }
        } else {
            gap = 0;
        }
    }

    let side_log = if is_x { log_x } else { log_z };
    let mut log_set = JavaBlockPosSet::new();
    for _ in 0..log_len {
        world.set(lx, ly, lz, side_log);
        log_set.insert((lx, ly, lz));
        lx += dx;
        lz += dz;
    }

    // AttachedToLogsDecorator(probability=0.1, directions=[UP], weighted: red_mushroom(2), brown_mushroom(1))
    // Shuffles logs using Util.shuffledCopy(logs, random) and calls Util.getRandom(directions, random) = nextInt(1)!
    let mut placed_logs: Vec<(i32, i32, i32)> = log_set.iter().collect();
    let mut i = placed_logs.len();
    while i > 1 {
        let swap_to = rng.next_u32_bounded(i as u32) as usize;
        placed_logs.swap(i - 1, swap_to);
        i -= 1;
    }
    for (px, py, pz) in placed_logs {
        let _ = rng.next_u32_bounded(1); // Util.getRandom(directions=[UP], random)
        if rng.next_f32() <= 0.1_f32 && b.is_air(world.get(px, py + 1, pz)) {
            let m = if rng.next_u32_bounded(3) < 2 {
                tb.red_mushroom
            } else {
                tb.brown_mushroom
            };
            world.set(px, py + 1, pz, m);
        }
    }
}

// ---------------------------------------------------------------------------
// Exact Paper 26.3 MultifaceGrowthFeature (`minecraft:glow_lichen`, step 9 idx 0)
// ---------------------------------------------------------------------------

/// Face direction bit indices matching `Direction.values()`:
/// 0=DOWN, 1=UP, 2=NORTH, 3=SOUTH, 4=WEST, 5=EAST
const GL_DIRS: [(i32, i32, i32); 6] = [
    (0, -1, 0),
    (0, 1, 0),
    (0, 0, -1),
    (0, 0, 1),
    (-1, 0, 0),
    (1, 0, 0),
];
const GL_OPP: [u8; 6] = [1, 0, 3, 2, 5, 4];

struct GlowLichenBlocks {
    /// Indexed by `mask = (down<<0)|(up<<1)|(north<<2)|(south<<3)|(west<<4)|(east<<5)|(waterlogged<<6)`.
    states: [u32; 128],
    can_be_placed_on: Vec<u32>,
}

impl GlowLichenBlocks {
    fn get() -> &'static Self {
        static CACHE: OnceLock<GlowLichenBlocks> = OnceLock::new();
        CACHE.get_or_init(Self::load)
    }

    fn load() -> Self {
        let bools = ["false", "true"];
        let mut states = [0u32; 128];
        for mask in 0..128usize {
            states[mask] = st_props(
                "minecraft:glow_lichen",
                &[
                    ("down", bools[mask & 1]),
                    ("east", bools[(mask >> 5) & 1]),
                    ("north", bools[(mask >> 2) & 1]),
                    ("south", bools[(mask >> 3) & 1]),
                    ("up", bools[(mask >> 1) & 1]),
                    ("waterlogged", bools[(mask >> 6) & 1]),
                    ("west", bools[(mask >> 4) & 1]),
                ],
            );
        }
        let can_be_placed_on = [
            "minecraft:stone",
            "minecraft:andesite",
            "minecraft:diorite",
            "minecraft:granite",
            "minecraft:dripstone_block",
            "minecraft:calcite",
            "minecraft:tuff",
            "minecraft:deepslate",
            "minecraft:sulfur",
            "minecraft:cinnabar",
        ]
        .iter()
        .map(|n| st(n))
        .filter(|&id| id != 0)
        .collect();
        Self {
            states,
            can_be_placed_on,
        }
    }

    #[inline]
    fn mask_of(&self, state: u32) -> Option<u8> {
        self.states
            .iter()
            .position(|&s| s == state)
            .map(|i| i as u8)
    }
}

fn util_shuffle(list: &mut [u8], rng: &mut WorldgenRandom) {
    let mut i = list.len();
    while i > 1 {
        let swap_to = rng.next_u32_bounded(i as u32) as usize;
        list.swap(i - 1, swap_to);
        i -= 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn place_glow_lichen(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    tb: &TreeBlocks,
    gl: &GlowLichenBlocks,
    ox: i32,
    oy: i32,
    oz: i32,
) {
    if !world.in_bounds(ox, oy, oz) {
        return;
    }
    let orig_state = world.get(ox, oy, oz);
    if !b.is_air(orig_state) && orig_state != b.water {
        return;
    }
    // validDirections() for glow_lichen: canPlaceOnCeiling=true, canPlaceOnFloor=false, canPlaceOnWall=true
    // Order: UP(1), NORTH(2), EAST(5), SOUTH(3), WEST(4)
    let mut search_dirs = [1u8, 2, 5, 3, 4];
    util_shuffle(&mut search_dirs, rng);

    if gl_place_if_possible(world, rng, b, tb, gl, ox, oy, oz, orig_state, &search_dirs) {
        return;
    }

    for &sdir in &search_dirs {
        let opp = GL_OPP[sdir as usize];
        let mut pdirs = [0u8; 5];
        let mut plen = 0usize;
        for &d in &[1u8, 2, 5, 3, 4] {
            if d != opp {
                pdirs[plen] = d;
                plen += 1;
            }
        }
        util_shuffle(&mut pdirs[..plen], rng);
        let (sdx, sdy, sdz) = GL_DIRS[sdir as usize];
        // Exact Paper MultifaceGrowthFeature.java line 80: pos.setWithOffset(origin, searchDirection)
        let px = ox + sdx;
        let py = oy + sdy;
        let pz = oz + sdz;
        for _ in 0..20 {
            if !world.in_bounds(px, py, pz) {
                break;
            }
            let st_cur = world.get(px, py, pz);
            if !b.is_air(st_cur) && st_cur != b.water && gl.mask_of(st_cur).is_none() {
                break;
            }
            if gl_place_if_possible(world, rng, b, tb, gl, px, py, pz, st_cur, &pdirs[..plen]) {
                return;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn gl_state_for_placement(
    world: &OwGrid<'_>,
    b: &LushBlocks,
    tb: &TreeBlocks,
    gl: &GlowLichenBlocks,
    px: i32,
    py: i32,
    pz: i32,
    old_state: u32,
    face: u8,
) -> Option<(u8, u32)> {
    let base_mask = if let Some(m) = gl.mask_of(old_state) {
        if (m & (1 << face)) != 0 {
            return None;
        }
        m
    } else if b.is_air(old_state) {
        0
    } else if old_state == b.water {
        1 << 6
    } else {
        return None;
    };
    let (dx, dy, dz) = GL_DIRS[face as usize];
    let nb = world.get(px + dx, py + dy, pz + dz);
    if !b.is_solid(nb) || tb.is_leaves(nb) || tb.is_non_solid_decor(nb) {
        return None;
    }
    let new_mask = base_mask | (1 << face);
    Some((new_mask, gl.states[new_mask as usize]))
}

#[allow(clippy::too_many_arguments)]
fn gl_place_if_possible(
    world: &mut OwGrid<'_>,
    rng: &mut WorldgenRandom,
    b: &LushBlocks,
    tb: &TreeBlocks,
    gl: &GlowLichenBlocks,
    px: i32,
    py: i32,
    pz: i32,
    old_state: u32,
    placement_dirs: &[u8],
) -> bool {
    for &pdir in placement_dirs {
        let (dx, dy, dz) = GL_DIRS[pdir as usize];
        let nb = world.get(px + dx, py + dy, pz + dz);
        if gl.can_be_placed_on.contains(&nb) {
            let Some((new_mask, new_state)) =
                gl_state_for_placement(world, b, tb, gl, px, py, pz, old_state, pdir)
            else {
                return false;
            };
            world.set(px, py, pz, new_state);
            if rng.next_f32() < 0.5_f32 {
                // MultifaceSpreader.spreadFromFaceTowardRandomDirection
                let mut all_dirs = [0u8, 1, 2, 3, 4, 5];
                util_shuffle(&mut all_dirs, rng);
                for &sdir in &all_dirs {
                    if (sdir / 2) == (pdir / 2) {
                        continue; // same axis
                    }
                    if (new_mask & (1 << pdir)) != 0 && (new_mask & (1 << sdir)) == 0 {
                        // SpreadType order: SAME_POSITION, SAME_PLANE, WRAP_AROUND
                        let (sdx, sdy, sdz) = GL_DIRS[sdir as usize];
                        let (fdx, fdy, fdz) = GL_DIRS[pdir as usize];
                        let candidates = [
                            (px, py, pz, sdir),
                            (px + sdx, py + sdy, pz + sdz, pdir),
                            (
                                px + sdx + fdx,
                                py + sdy + fdy,
                                pz + sdz + fdz,
                                GL_OPP[sdir as usize],
                            ),
                        ];
                        let mut spread_done = false;
                        for &(tx, ty, tz, tface) in &candidates {
                            if !world.in_bounds(tx, ty, tz) {
                                continue;
                            }
                            let cur = world.get(tx, ty, tz);
                            if let Some((_, st_out)) =
                                gl_state_for_placement(world, b, tb, gl, tx, ty, tz, cur, tface)
                            {
                                world.set(tx, ty, tz, st_out);
                                spread_done = true;
                                break;
                            }
                        }
                        if spread_done {
                            break;
                        }
                    }
                }
            }
            return true;
        }
    }
    false
}

struct MonsterRoomBlocks {
    air: u32,
    cave_air: u32,
    void_air: u32,
    cobble: u32,
    mossy: u32,
    spawner: u32,
    bedrock: u32,
    chest_n: u32,
    chest_s: u32,
    chest_w: u32,
    chest_e: u32,
}

impl MonsterRoomBlocks {
    fn get() -> &'static Self {
        static CACHE: OnceLock<MonsterRoomBlocks> = OnceLock::new();
        CACHE.get_or_init(|| Self {
            air: 0,
            cave_air: st("minecraft:cave_air"),
            void_air: st("minecraft:void_air"),
            cobble: st("minecraft:cobblestone"),
            mossy: st("minecraft:mossy_cobblestone"),
            spawner: st("minecraft:spawner"),
            bedrock: st("minecraft:bedrock"),
            chest_n: st_props(
                "minecraft:chest",
                &[
                    ("facing", "north"),
                    ("type", "single"),
                    ("waterlogged", "false"),
                ],
            ),
            chest_s: st_props(
                "minecraft:chest",
                &[
                    ("facing", "south"),
                    ("type", "single"),
                    ("waterlogged", "false"),
                ],
            ),
            chest_w: st_props(
                "minecraft:chest",
                &[
                    ("facing", "west"),
                    ("type", "single"),
                    ("waterlogged", "false"),
                ],
            ),
            chest_e: st_props(
                "minecraft:chest",
                &[
                    ("facing", "east"),
                    ("type", "single"),
                    ("waterlogged", "false"),
                ],
            ),
        })
    }
}

/// Applies Overworld step 3 `monster_room` (idx 0) and `monster_room_deep` (idx 1)
/// for a single chunk `(cx, cz)` inside the 5x5 terrain grid.
#[allow(clippy::too_many_arguments)]
pub fn apply_overworld_step3_monster_rooms_chunk(
    seed: i64,
    center_pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid: &mut [Chunk],
    cx: i32,
    cz: i32,
) {
    apply_overworld_step3_monster_rooms_chunk_with_zoom(
        seed,
        obfuscate_seed_sha256(seed),
        center_pos,
        min_y,
        height,
        grid,
        cx,
        cz,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_overworld_step3_monster_rooms_chunk_with_zoom(
    seed: i64,
    zoom_seed: i64,
    center_pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid: &mut [Chunk],
    cx: i32,
    cz: i32,
) {
    let dim = (grid.len() as f64).sqrt().round() as i32;
    let half = dim / 2;
    let max_y = min_y + height - 1;
    let mut world = OwGrid {
        dim,
        min_cx: center_pos.x - half,
        min_cz: center_pos.z - half,
        min_y,
        max_y,
        zoom_seed,
        grid,
        world_surface_wg: Cow::Borrowed(&[]),
        ocean_floor_wg: Cow::Borrowed(&[]),
        present_biomes: None,
    };
    let mr = MonsterRoomBlocks::get();
    let (
        air,
        cave_air,
        void_air,
        cobble,
        mossy,
        spawner,
        bedrock,
        chest_n,
        chest_s,
        chest_w,
        chest_e,
    ) = (
        mr.air,
        mr.cave_air,
        mr.void_air,
        mr.cobble,
        mr.mossy,
        mr.spawner,
        mr.bedrock,
        mr.chest_n,
        mr.chest_s,
        mr.chest_w,
        mr.chest_e,
    );
    let is_chest = |s: u32| s == chest_n || s == chest_s || s == chest_w || s == chest_e;
    let is_air = |s: u32| s == air || s == cave_air || s == void_air;
    let regs = GameRegistries::global();
    let is_solid = |s: u32| !is_air(s) && !regs.is_fluid_state(s);

    let origin_x = cx * 16;
    let origin_z = cz * 16;
    let mut rng = WorldgenRandom::new_xoroshiro(0);
    let dec_seed = rng.set_decoration_seed(seed, origin_x, origin_z);

    // (feature_index, count, lo_y, hi_y) — step 3: 0=fossil_upper, 1=fossil_lower, 2=monster_room, 3=monster_room_deep
    let configs = [
        (2i32, 10usize, 0i32, max_y),
        (3i32, 4usize, min_y + 6, -1i32),
    ];
    for (fidx, count, lo_y, hi_y) in configs {
        rng.set_feature_seed(dec_seed, fidx, 3);
        for _ in 0..count {
            let ox = origin_x + rng.next_u32_bounded(16) as i32;
            let oz = origin_z + rng.next_u32_bounded(16) as i32;
            let oy = next_inclusive(&mut rng, lo_y, hi_y);
            let xr = rng.next_u32_bounded(2) as i32 + 2;
            let min_x = -xr - 1;
            let max_x = xr + 1;
            let zr = rng.next_u32_bounded(2) as i32 + 2;
            let min_z = -zr - 1;
            let max_z = zr + 1;
            let mut hole_count = 0i32;
            let mut ok = true;
            'scan: for dx in min_x..=max_x {
                for dy in -1..=4 {
                    for dz in min_z..=max_z {
                        let st_cur = world.get(ox + dx, oy + dy, oz + dz);
                        let solid = is_solid(st_cur);
                        if (dy == -1 || dy == 4) && !solid {
                            ok = false;
                            break 'scan;
                        }
                        if (dx == min_x || dx == max_x || dz == min_z || dz == max_z)
                            && dy == 0
                            && is_air(st_cur)
                            && is_air(world.get(ox + dx, oy + 1, oz + dz))
                        {
                            hole_count += 1;
                        }
                    }
                }
            }
            if !ok || !(1..=5).contains(&hole_count) {
                continue;
            }
            for dx in min_x..=max_x {
                for dy in (-1..=3).rev() {
                    for dz in min_z..=max_z {
                        let wx = ox + dx;
                        let wy = oy + dy;
                        let wz = oz + dz;
                        let cur = world.get(wx, wy, wz);
                        if dx == min_x || dy == -1 || dz == min_z || dx == max_x || dz == max_z {
                            if wy >= min_y && !is_solid(world.get(wx, wy - 1, wz)) {
                                world.set(wx, wy, wz, cave_air);
                            } else if is_solid(cur) && !is_chest(cur) {
                                let blk = if dy == -1 && rng.next_u32_bounded(4) != 0 {
                                    mossy
                                } else {
                                    cobble
                                };
                                if cur != bedrock && cur != spawner {
                                    world.set(wx, wy, wz, blk);
                                }
                            }
                        } else if !is_chest(cur) && cur != spawner && cur != bedrock {
                            world.set(wx, wy, wz, cave_air);
                        }
                    }
                }
            }
            for _ in 0..2 {
                for _ in 0..3 {
                    let xc = ox + rng.next_u32_bounded((xr * 2 + 1) as u32) as i32 - xr;
                    let yc = oy;
                    let zc = oz + rng.next_u32_bounded((zr * 2 + 1) as u32) as i32 - zr;
                    if is_air(world.get(xc, yc, zc)) {
                        let n = is_solid(world.get(xc, yc, zc - 1));
                        let s = is_solid(world.get(xc, yc, zc + 1));
                        let w = is_solid(world.get(xc - 1, yc, zc));
                        let e = is_solid(world.get(xc + 1, yc, zc));
                        if u8::from(n) + u8::from(s) + u8::from(w) + u8::from(e) == 1 {
                            let c_st = if n {
                                chest_s
                            } else if s {
                                chest_n
                            } else if w {
                                chest_e
                            } else {
                                chest_w
                            };
                            world.set(xc, yc, zc, c_st);
                            let _ = rng.next_i64();
                            break;
                        }
                    }
                }
            }
            if world.get(ox, oy, oz) != bedrock {
                world.set(ox, oy, oz, spawner);
            }
        }
    }
}
