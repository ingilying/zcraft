#![allow(clippy::too_many_arguments)]
//! Exact Paper 26.3 `MineshaftStructure` & `MineshaftPieces` (`step 3: UNDERGROUND_STRUCTURES`).

use std::sync::OnceLock;

use crate::core::{BlockStateTable, ChunkPos, GameRegistries, Identifier};

use super::chunk::Chunk;
use super::noise::{WorldgenRandom, biome_manager_quart, obfuscate_seed_sha256};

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dir {
    North,
    East,
    South,
    West,
}

#[derive(Clone, Copy, Debug)]
struct BBox {
    min_x: i32,
    min_y: i32,
    min_z: i32,
    max_x: i32,
    max_y: i32,
    max_z: i32,
}

impl BBox {
    fn new(min_x: i32, min_y: i32, min_z: i32, max_x: i32, max_y: i32, max_z: i32) -> Self {
        Self {
            min_x,
            min_y,
            min_z,
            max_x,
            max_y,
            max_z,
        }
    }

    fn moved(self, dx: i32, dy: i32, dz: i32) -> Self {
        Self {
            min_x: self.min_x + dx,
            min_y: self.min_y + dy,
            min_z: self.min_z + dz,
            max_x: self.max_x + dx,
            max_y: self.max_y + dy,
            max_z: self.max_z + dz,
        }
    }

    #[inline]
    fn x_span(&self) -> i32 {
        self.max_x - self.min_x + 1
    }

    #[inline]
    fn y_span(&self) -> i32 {
        self.max_y - self.min_y + 1
    }

    #[inline]
    fn z_span(&self) -> i32 {
        self.max_z - self.min_z + 1
    }

    #[inline]
    fn intersects(&self, o: &Self) -> bool {
        self.max_x >= o.min_x
            && self.min_x <= o.max_x
            && self.max_z >= o.min_z
            && self.min_z <= o.max_z
            && self.max_y >= o.min_y
            && self.min_y <= o.max_y
    }

    #[inline]
    fn is_inside(&self, x: i32, y: i32, z: i32) -> bool {
        x >= self.min_x
            && x <= self.max_x
            && y >= self.min_y
            && y <= self.max_y
            && z >= self.min_z
            && z <= self.max_z
    }
}

#[derive(Clone, Debug)]
enum PieceKind {
    Room {
        entrances: Vec<BBox>,
    },
    Corridor {
        has_rails: bool,
        spider_corridor: bool,
        has_placed_spider: bool,
        num_sections: i32,
    },
    Crossing {
        direction: Dir,
        is_two_floored: bool,
    },
    Stairs,
}

#[derive(Clone, Debug)]
struct Piece {
    kind: PieceKind,
    gen_depth: i32,
    bb: BBox,
    /// `None` for Room and Crossing (world-space coordinates), `Some(dir)` for Corridor and Stairs.
    orientation: Option<Dir>,
}

impl Piece {
    #[inline]
    fn world_pos(&self, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
        match self.orientation {
            None => (x, y, z),
            Some(Dir::North) => (self.bb.min_x + x, self.bb.min_y + y, self.bb.max_z - z),
            Some(Dir::South) => (self.bb.min_x + x, self.bb.min_y + y, self.bb.min_z + z),
            Some(Dir::West) => (self.bb.max_x - z, self.bb.min_y + y, self.bb.min_z + x),
            Some(Dir::East) => (self.bb.min_x + z, self.bb.min_y + y, self.bb.min_z + x),
        }
    }
}

struct MineshaftBuilder {
    start_min_x: i32,
    start_min_z: i32,
    pieces: Vec<Piece>,
}

impl MineshaftBuilder {
    fn has_collision(&self, bb: &BBox) -> bool {
        self.pieces.iter().any(|p| p.bb.intersects(bb))
    }

    fn find_corridor_size(
        &self,
        rng: &mut WorldgenRandom,
        fx: i32,
        fy: i32,
        fz: i32,
        dir: Dir,
    ) -> Option<BBox> {
        let mut len = rng.next_u32_bounded(3) as i32 + 2;
        while len > 0 {
            let bl = len * 5;
            let raw = match dir {
                Dir::North => BBox::new(0, 0, -(bl - 1), 2, 2, 0),
                Dir::South => BBox::new(0, 0, 0, 2, 2, bl - 1),
                Dir::West => BBox::new(-(bl - 1), 0, 0, 0, 2, 2),
                Dir::East => BBox::new(0, 0, 0, bl - 1, 2, 2),
            };
            let bb = raw.moved(fx, fy, fz);
            if !self.has_collision(&bb) {
                return Some(bb);
            }
            len -= 1;
        }
        None
    }

    fn find_crossing(
        &self,
        rng: &mut WorldgenRandom,
        fx: i32,
        fy: i32,
        fz: i32,
        dir: Dir,
    ) -> Option<BBox> {
        let y1 = if rng.next_u32_bounded(4) == 0 { 6 } else { 2 };
        let raw = match dir {
            Dir::North => BBox::new(-1, 0, -4, 3, y1, 0),
            Dir::South => BBox::new(-1, 0, 0, 3, y1, 4),
            Dir::West => BBox::new(-4, 0, -1, 0, y1, 3),
            Dir::East => BBox::new(0, 0, -1, 4, y1, 3),
        };
        let bb = raw.moved(fx, fy, fz);
        if self.has_collision(&bb) {
            None
        } else {
            Some(bb)
        }
    }

    fn find_stairs(&self, fx: i32, fy: i32, fz: i32, dir: Dir) -> Option<BBox> {
        let raw = match dir {
            Dir::North => BBox::new(0, -5, -8, 2, 2, 0),
            Dir::South => BBox::new(0, -5, 0, 2, 2, 8),
            Dir::West => BBox::new(-8, -5, 0, 0, 2, 2),
            Dir::East => BBox::new(0, -5, 0, 8, 2, 2),
        };
        let bb = raw.moved(fx, fy, fz);
        if self.has_collision(&bb) {
            None
        } else {
            Some(bb)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn generate_and_add(
        &mut self,
        rng: &mut WorldgenRandom,
        fx: i32,
        fy: i32,
        fz: i32,
        dir: Dir,
        depth: i32,
    ) -> Option<BBox> {
        if depth > 8 {
            return None;
        }
        if (fx - self.start_min_x).abs() > 80 || (fz - self.start_min_z).abs() > 80 {
            return None;
        }
        let sel = rng.next_u32_bounded(100);
        let new_piece = if sel >= 80 {
            self.find_crossing(rng, fx, fy, fz, dir).map(|bb| Piece {
                kind: PieceKind::Crossing {
                    direction: dir,
                    is_two_floored: bb.y_span() > 3,
                },
                gen_depth: depth + 1,
                bb,
                orientation: None,
            })
        } else if sel >= 70 {
            self.find_stairs(fx, fy, fz, dir).map(|bb| Piece {
                kind: PieceKind::Stairs,
                gen_depth: depth + 1,
                bb,
                orientation: Some(dir),
            })
        } else {
            self.find_corridor_size(rng, fx, fy, fz, dir).map(|bb| {
                let has_rails = rng.next_u32_bounded(3) == 0;
                let spider_corridor = !has_rails && rng.next_u32_bounded(23) == 0;
                let num_sections = match dir {
                    Dir::North | Dir::South => bb.z_span() / 5,
                    Dir::West | Dir::East => bb.x_span() / 5,
                };
                Piece {
                    kind: PieceKind::Corridor {
                        has_rails,
                        spider_corridor,
                        has_placed_spider: false,
                        num_sections,
                    },
                    gen_depth: depth + 1,
                    bb,
                    orientation: Some(dir),
                }
            })
        };

        if let Some(p) = new_piece {
            let bb = p.bb;
            let idx = self.pieces.len();
            self.pieces.push(p);
            self.add_children(idx, rng);
            Some(bb)
        } else {
            None
        }
    }

    fn add_children(&mut self, idx: usize, rng: &mut WorldgenRandom) {
        let bb = self.pieces[idx].bb;
        let depth = self.pieces[idx].gen_depth;
        let orientation = self.pieces[idx].orientation;
        let kind_tag = match &self.pieces[idx].kind {
            PieceKind::Room { .. } => 0,
            PieceKind::Corridor { .. } => 1,
            PieceKind::Crossing {
                direction,
                is_two_floored,
            } => {
                let dir = *direction;
                let two = *is_two_floored;
                match dir {
                    Dir::North => {
                        self.generate_and_add(
                            rng,
                            bb.min_x + 1,
                            bb.min_y,
                            bb.min_z - 1,
                            Dir::North,
                            depth,
                        );
                        self.generate_and_add(
                            rng,
                            bb.min_x - 1,
                            bb.min_y,
                            bb.min_z + 1,
                            Dir::West,
                            depth,
                        );
                        self.generate_and_add(
                            rng,
                            bb.max_x + 1,
                            bb.min_y,
                            bb.min_z + 1,
                            Dir::East,
                            depth,
                        );
                    }
                    Dir::South => {
                        self.generate_and_add(
                            rng,
                            bb.min_x + 1,
                            bb.min_y,
                            bb.max_z + 1,
                            Dir::South,
                            depth,
                        );
                        self.generate_and_add(
                            rng,
                            bb.min_x - 1,
                            bb.min_y,
                            bb.min_z + 1,
                            Dir::West,
                            depth,
                        );
                        self.generate_and_add(
                            rng,
                            bb.max_x + 1,
                            bb.min_y,
                            bb.min_z + 1,
                            Dir::East,
                            depth,
                        );
                    }
                    Dir::West => {
                        self.generate_and_add(
                            rng,
                            bb.min_x + 1,
                            bb.min_y,
                            bb.min_z - 1,
                            Dir::North,
                            depth,
                        );
                        self.generate_and_add(
                            rng,
                            bb.min_x + 1,
                            bb.min_y,
                            bb.max_z + 1,
                            Dir::South,
                            depth,
                        );
                        self.generate_and_add(
                            rng,
                            bb.min_x - 1,
                            bb.min_y,
                            bb.min_z + 1,
                            Dir::West,
                            depth,
                        );
                    }
                    Dir::East => {
                        self.generate_and_add(
                            rng,
                            bb.min_x + 1,
                            bb.min_y,
                            bb.min_z - 1,
                            Dir::North,
                            depth,
                        );
                        self.generate_and_add(
                            rng,
                            bb.min_x + 1,
                            bb.min_y,
                            bb.max_z + 1,
                            Dir::South,
                            depth,
                        );
                        self.generate_and_add(
                            rng,
                            bb.max_x + 1,
                            bb.min_y,
                            bb.min_z + 1,
                            Dir::East,
                            depth,
                        );
                    }
                }
                if two {
                    if rng.next_bool() {
                        self.generate_and_add(
                            rng,
                            bb.min_x + 1,
                            bb.min_y + 4,
                            bb.min_z - 1,
                            Dir::North,
                            depth,
                        );
                    }
                    if rng.next_bool() {
                        self.generate_and_add(
                            rng,
                            bb.min_x - 1,
                            bb.min_y + 4,
                            bb.min_z + 1,
                            Dir::West,
                            depth,
                        );
                    }
                    if rng.next_bool() {
                        self.generate_and_add(
                            rng,
                            bb.max_x + 1,
                            bb.min_y + 4,
                            bb.min_z + 1,
                            Dir::East,
                            depth,
                        );
                    }
                    if rng.next_bool() {
                        self.generate_and_add(
                            rng,
                            bb.min_x + 1,
                            bb.min_y + 4,
                            bb.max_z + 1,
                            Dir::South,
                            depth,
                        );
                    }
                }
                return;
            }
            PieceKind::Stairs => 3,
        };

        if kind_tag == 0 {
            // MineShaftRoom
            let height_space = (bb.y_span() - 4).max(1) as u32;
            let mut entrances = Vec::new();
            let mut pos = 0;
            while pos < bb.x_span() {
                pos += rng.next_u32_bounded(bb.x_span() as u32) as i32;
                if pos + 3 > bb.x_span() {
                    break;
                }
                let fy = bb.min_y + rng.next_u32_bounded(height_space) as i32 + 1;
                if let Some(cb) =
                    self.generate_and_add(rng, bb.min_x + pos, fy, bb.min_z - 1, Dir::North, depth)
                {
                    entrances.push(BBox::new(
                        cb.min_x,
                        cb.min_y,
                        bb.min_z,
                        cb.max_x,
                        cb.max_y,
                        bb.min_z + 1,
                    ));
                }
                pos += 4;
            }
            pos = 0;
            while pos < bb.x_span() {
                pos += rng.next_u32_bounded(bb.x_span() as u32) as i32;
                if pos + 3 > bb.x_span() {
                    break;
                }
                let fy = bb.min_y + rng.next_u32_bounded(height_space) as i32 + 1;
                if let Some(cb) =
                    self.generate_and_add(rng, bb.min_x + pos, fy, bb.max_z + 1, Dir::South, depth)
                {
                    entrances.push(BBox::new(
                        cb.min_x,
                        cb.min_y,
                        bb.max_z - 1,
                        cb.max_x,
                        cb.max_y,
                        bb.max_z,
                    ));
                }
                pos += 4;
            }
            pos = 0;
            while pos < bb.z_span() {
                pos += rng.next_u32_bounded(bb.z_span() as u32) as i32;
                if pos + 3 > bb.z_span() {
                    break;
                }
                let fy = bb.min_y + rng.next_u32_bounded(height_space) as i32 + 1;
                if let Some(cb) =
                    self.generate_and_add(rng, bb.min_x - 1, fy, bb.min_z + pos, Dir::West, depth)
                {
                    entrances.push(BBox::new(
                        bb.min_x,
                        cb.min_y,
                        cb.min_z,
                        bb.min_x + 1,
                        cb.max_y,
                        cb.max_z,
                    ));
                }
                pos += 4;
            }
            pos = 0;
            while pos < bb.z_span() {
                pos += rng.next_u32_bounded(bb.z_span() as u32) as i32;
                if pos + 3 > bb.z_span() {
                    break;
                }
                let fy = bb.min_y + rng.next_u32_bounded(height_space) as i32 + 1;
                if let Some(cb) =
                    self.generate_and_add(rng, bb.max_x + 1, fy, bb.min_z + pos, Dir::East, depth)
                {
                    entrances.push(BBox::new(
                        bb.max_x - 1,
                        cb.min_y,
                        cb.min_z,
                        bb.max_x,
                        cb.max_y,
                        cb.max_z,
                    ));
                }
                pos += 4;
            }
            if let PieceKind::Room {
                entrances: ref mut dst,
            } = self.pieces[idx].kind
            {
                *dst = entrances;
            }
        } else if kind_tag == 1 {
            // MineShaftCorridor
            let end_sel = rng.next_u32_bounded(4);
            if let Some(dir) = orientation {
                let y_off = bb.min_y - 1 + rng.next_u32_bounded(3) as i32;
                match dir {
                    Dir::North => {
                        if end_sel <= 1 {
                            self.generate_and_add(
                                rng,
                                bb.min_x,
                                y_off,
                                bb.min_z - 1,
                                Dir::North,
                                depth,
                            );
                        } else if end_sel == 2 {
                            self.generate_and_add(
                                rng,
                                bb.min_x - 1,
                                y_off,
                                bb.min_z,
                                Dir::West,
                                depth,
                            );
                        } else {
                            self.generate_and_add(
                                rng,
                                bb.max_x + 1,
                                y_off,
                                bb.min_z,
                                Dir::East,
                                depth,
                            );
                        }
                    }
                    Dir::South => {
                        if end_sel <= 1 {
                            self.generate_and_add(
                                rng,
                                bb.min_x,
                                y_off,
                                bb.max_z + 1,
                                Dir::South,
                                depth,
                            );
                        } else if end_sel == 2 {
                            self.generate_and_add(
                                rng,
                                bb.min_x - 1,
                                y_off,
                                bb.max_z - 3,
                                Dir::West,
                                depth,
                            );
                        } else {
                            self.generate_and_add(
                                rng,
                                bb.max_x + 1,
                                y_off,
                                bb.max_z - 3,
                                Dir::East,
                                depth,
                            );
                        }
                    }
                    Dir::West => {
                        if end_sel <= 1 {
                            self.generate_and_add(
                                rng,
                                bb.min_x - 1,
                                y_off,
                                bb.min_z,
                                Dir::West,
                                depth,
                            );
                        } else if end_sel == 2 {
                            self.generate_and_add(
                                rng,
                                bb.min_x,
                                y_off,
                                bb.min_z - 1,
                                Dir::North,
                                depth,
                            );
                        } else {
                            self.generate_and_add(
                                rng,
                                bb.min_x,
                                y_off,
                                bb.max_z + 1,
                                Dir::South,
                                depth,
                            );
                        }
                    }
                    Dir::East => {
                        if end_sel <= 1 {
                            self.generate_and_add(
                                rng,
                                bb.max_x + 1,
                                y_off,
                                bb.min_z,
                                Dir::East,
                                depth,
                            );
                        } else if end_sel == 2 {
                            self.generate_and_add(
                                rng,
                                bb.max_x - 3,
                                y_off,
                                bb.min_z - 1,
                                Dir::North,
                                depth,
                            );
                        } else {
                            self.generate_and_add(
                                rng,
                                bb.max_x - 3,
                                y_off,
                                bb.max_z + 1,
                                Dir::South,
                                depth,
                            );
                        }
                    }
                }
            }
            if depth < 8 {
                if matches!(orientation, Some(Dir::North | Dir::South)) {
                    let mut z = bb.min_z + 3;
                    while z + 3 <= bb.max_z {
                        let s = rng.next_u32_bounded(5);
                        if s == 0 {
                            self.generate_and_add(
                                rng,
                                bb.min_x - 1,
                                bb.min_y,
                                z,
                                Dir::West,
                                depth + 1,
                            );
                        } else if s == 1 {
                            self.generate_and_add(
                                rng,
                                bb.max_x + 1,
                                bb.min_y,
                                z,
                                Dir::East,
                                depth + 1,
                            );
                        }
                        z += 5;
                    }
                } else {
                    let mut x = bb.min_x + 3;
                    while x + 3 <= bb.max_x {
                        let s = rng.next_u32_bounded(5);
                        if s == 0 {
                            self.generate_and_add(
                                rng,
                                x,
                                bb.min_y,
                                bb.min_z - 1,
                                Dir::North,
                                depth + 1,
                            );
                        } else if s == 1 {
                            self.generate_and_add(
                                rng,
                                x,
                                bb.min_y,
                                bb.max_z + 1,
                                Dir::South,
                                depth + 1,
                            );
                        }
                        x += 5;
                    }
                }
            }
        } else if kind_tag == 3 {
            // MineShaftStairs
            if let Some(dir) = orientation {
                match dir {
                    Dir::North => {
                        self.generate_and_add(
                            rng,
                            bb.min_x,
                            bb.min_y,
                            bb.min_z - 1,
                            Dir::North,
                            depth,
                        );
                    }
                    Dir::South => {
                        self.generate_and_add(
                            rng,
                            bb.min_x,
                            bb.min_y,
                            bb.max_z + 1,
                            Dir::South,
                            depth,
                        );
                    }
                    Dir::West => {
                        self.generate_and_add(
                            rng,
                            bb.min_x - 1,
                            bb.min_y,
                            bb.min_z,
                            Dir::West,
                            depth,
                        );
                    }
                    Dir::East => {
                        self.generate_and_add(
                            rng,
                            bb.max_x + 1,
                            bb.min_y,
                            bb.min_z,
                            Dir::East,
                            depth,
                        );
                    }
                }
            }
        }
    }

    fn build_normal(
        seed: i64,
        start_cx: i32,
        start_cz: i32,
        sea_level: i32,
        min_y: i32,
    ) -> (BBox, Vec<Piece>) {
        let mut rng = WorldgenRandom::new_legacy(0);
        rng.set_large_feature_seed(seed, start_cx, start_cz);
        let _ = rng.next_f64(); // MineshaftStructure.findGenerationPoint skips 1 nextDouble()
        let west = start_cx * 16 + 2;
        let north = start_cz * 16 + 2;
        let room_bb = BBox::new(
            west,
            50,
            north,
            west + 7 + rng.next_u32_bounded(6) as i32,
            54 + rng.next_u32_bounded(6) as i32,
            north + 7 + rng.next_u32_bounded(6) as i32,
        );
        let mut b = Self {
            start_min_x: room_bb.min_x,
            start_min_z: room_bb.min_z,
            pieces: vec![Piece {
                kind: PieceKind::Room {
                    entrances: Vec::new(),
                },
                gen_depth: 0,
                bb: room_bb,
                orientation: None,
            }],
        };
        b.add_children(0, &mut rng);

        // moveBelowSeaLevel(sea_level, min_y, rng, 10)
        let mut enc = b.pieces[0].bb;
        for p in &b.pieces[1..] {
            enc.min_x = enc.min_x.min(p.bb.min_x);
            enc.min_y = enc.min_y.min(p.bb.min_y);
            enc.min_z = enc.min_z.min(p.bb.min_z);
            enc.max_x = enc.max_x.max(p.bb.max_x);
            enc.max_y = enc.max_y.max(p.bb.max_y);
            enc.max_z = enc.max_z.max(p.bb.max_z);
        }
        let max_y_allowed = sea_level - 10;
        let mut y1_pos = enc.y_span() + min_y + 1;
        if y1_pos < max_y_allowed {
            y1_pos += rng.next_u32_bounded((max_y_allowed - y1_pos) as u32) as i32;
        }
        let dy = y1_pos - enc.max_y;
        enc = enc.moved(0, dy, 0);
        for p in &mut b.pieces {
            p.bb = p.bb.moved(0, dy, 0);
            if let PieceKind::Room { entrances } = &mut p.kind {
                for e in entrances.iter_mut() {
                    *e = e.moved(0, dy, 0);
                }
            }
        }
        (enc, b.pieces)
    }
}

struct MineshaftBlocks {
    air: u32,
    cave_air: u32,
    void_air: u32,
    lava: u32,
    oak_log: u32,
    oak_planks: u32,
    oak_fence: u32,
    oak_fence_w: u32,
    oak_fence_e: u32,
    oak_fence_n: u32,
    oak_fence_s: u32,
    iron_chain: u32,
    cobweb: u32,
    spawner: u32,
    rail_ns: u32,
    rail_ew: u32,
    wall_torch: [u32; 4], // N=0, E=1, S=2, W=3
    falling_blocks: [u32; 3],
    deep_dark_biome: u32,
}

impl MineshaftBlocks {
    fn get() -> &'static Self {
        static CACHE: OnceLock<MineshaftBlocks> = OnceLock::new();
        CACHE.get_or_init(Self::load)
    }

    fn load() -> Self {
        let dirs = ["north", "east", "south", "west"];
        let mut wall_torch = [0u32; 4];
        for (i, d) in dirs.iter().enumerate() {
            wall_torch[i] = st_props("minecraft:wall_torch", &[("facing", d)]);
        }
        Self {
            air: 0,
            cave_air: st("minecraft:cave_air"),
            void_air: st("minecraft:void_air"),
            lava: st("minecraft:lava"),
            oak_log: st_props("minecraft:oak_log", &[("axis", "y")]),
            oak_planks: st("minecraft:oak_planks"),
            oak_fence: st("minecraft:oak_fence"),
            oak_fence_w: st_props(
                "minecraft:oak_fence",
                &[("west", "true"), ("waterlogged", "false")],
            ),
            oak_fence_e: st_props(
                "minecraft:oak_fence",
                &[("east", "true"), ("waterlogged", "false")],
            ),
            oak_fence_n: st_props(
                "minecraft:oak_fence",
                &[("north", "true"), ("waterlogged", "false")],
            ),
            oak_fence_s: st_props(
                "minecraft:oak_fence",
                &[("south", "true"), ("waterlogged", "false")],
            ),
            iron_chain: st("minecraft:iron_chain"),
            cobweb: st("minecraft:cobweb"),
            spawner: st("minecraft:spawner"),
            rail_ns: st_props(
                "minecraft:rail",
                &[("shape", "north_south"), ("waterlogged", "false")],
            ),
            rail_ew: st_props(
                "minecraft:rail",
                &[("shape", "east_west"), ("waterlogged", "false")],
            ),
            wall_torch,
            falling_blocks: [
                st("minecraft:sand"),
                st("minecraft:red_sand"),
                st("minecraft:gravel"),
            ],
            deep_dark_biome: biome_id("minecraft:deep_dark"),
        }
    }

    #[inline]
    fn is_air(&self, s: u32) -> bool {
        s == self.air || s == self.cave_air || s == self.void_air
    }

    #[inline]
    fn is_protected(&self, s: u32) -> bool {
        s == self.oak_planks
            || s == self.oak_log
            || s == self.oak_fence
            || s == self.oak_fence_w
            || s == self.oak_fence_e
            || s == self.oak_fence_n
            || s == self.oak_fence_s
            || s == self.iron_chain
    }

    #[inline]
    fn is_solid(&self, s: u32) -> bool {
        !self.is_air(s)
            && !GameRegistries::global().is_fluid_state(s)
            && s != self.cobweb
            && s != self.rail_ns
            && s != self.rail_ew
            && !self.wall_torch.contains(&s)
            && s != self.iron_chain
    }

    fn oriented_fence_side(&self, dir: Option<Dir>, is_west: bool) -> u32 {
        match (dir, is_west) {
            (Some(Dir::West), true) => self.oak_fence_n,
            (Some(Dir::West), false) => self.oak_fence_s,
            (Some(Dir::East), true) => self.oak_fence_n,
            (Some(Dir::East), false) => self.oak_fence_s,
            (_, true) => self.oak_fence_w,
            (_, false) => self.oak_fence_e,
        }
    }

    fn oriented_rail(&self, dir: Option<Dir>, ns: bool) -> u32 {
        let rotated = matches!(dir, Some(Dir::West | Dir::East));
        if ns ^ rotated {
            self.rail_ns
        } else {
            self.rail_ew
        }
    }

    fn oriented_torch(&self, dir: Option<Dir>, local_south: bool) -> u32 {
        // StructurePiece.setOrientation mirrors SOUTH and WEST before
        // rotating EAST/WEST clockwise. NORTH keeps the local facing.
        let idx = match (dir, local_south) {
            (Some(Dir::North) | None, true) => 2,
            (Some(Dir::North) | None, false) => 0,
            (Some(Dir::South), true) => 0,
            (Some(Dir::South), false) => 2,
            (Some(Dir::West), true) => 1,
            (Some(Dir::West), false) => 3,
            (Some(Dir::East), true) => 3,
            (Some(Dir::East), false) => 1,
        };
        self.wall_torch[idx]
    }
}

struct MsGrid<'a> {
    dim: i32,
    min_cx: i32,
    min_cz: i32,
    min_y: i32,
    max_y: i32,
    zoom_seed: i64,
    grid: &'a mut [Chunk],
    ocean_floor: Vec<i32>,
}

impl<'a> MsGrid<'a> {
    fn new(seed: i64, center: ChunkPos, min_y: i32, height: i32, grid: &'a mut [Chunk]) -> Self {
        let dim = (grid.len() as f64).sqrt().round() as i32;
        let half = dim / 2;
        let min_cx = center.x - half;
        let min_cz = center.z - half;
        let max_y = min_y + height - 1;
        let regs = GameRegistries::global();
        let side = (dim as usize) * 16;
        let mut ocean_floor = vec![min_y; side * side];
        for cz in 0..(dim as usize) {
            for cx in 0..(dim as usize) {
                let c = &grid[cz * (dim as usize) + cx];
                for lz in 0..16usize {
                    for lx in 0..16usize {
                        let mut top = min_y;
                        for y in (min_y..=max_y).rev() {
                            let s = c.get_block(lx, y, lz);
                            if s != 0 && !regs.is_fluid_state(s) {
                                top = y + 1;
                                break;
                            }
                        }
                        ocean_floor[(cz * 16 + lz) * side + (cx * 16 + lx)] = top;
                    }
                }
            }
        }
        Self {
            dim,
            min_cx,
            min_cz,
            min_y,
            max_y,
            zoom_seed: obfuscate_seed_sha256(seed),
            grid,
            ocean_floor,
        }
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

    #[inline]
    fn ocean_floor_y(&self, wx: i32, wz: i32) -> i32 {
        let side = self.dim * 16;
        let gx = wx - self.min_cx * 16;
        let gz = wz - self.min_cz * 16;
        if (0..side).contains(&gx) && (0..side).contains(&gz) {
            self.ocean_floor[(gz as usize) * (side as usize) + (gx as usize)]
        } else {
            self.min_y
        }
    }

    fn is_interior(&self, p: &Piece, x: i32, y: i32, z: i32, chunk_bb: &BBox) -> bool {
        let (wx, wy, wz) = p.world_pos(x, y, z);
        chunk_bb.is_inside(wx, wy, wz) && wy < self.ocean_floor_y(wx, wz)
    }

    fn place_block(
        &mut self,
        p: &Piece,
        chunk_bb: &BBox,
        b: &MineshaftBlocks,
        x: i32,
        y: i32,
        z: i32,
        state: u32,
    ) {
        let (wx, wy, wz) = p.world_pos(x, y, z);
        if chunk_bb.is_inside(wx, wy, wz) && !b.is_protected(self.get(wx, wy, wz)) {
            self.set(wx, wy, wz, state);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn gen_box(
        &mut self,
        p: &Piece,
        chunk_bb: &BBox,
        b: &MineshaftBlocks,
        x0: i32,
        y0: i32,
        z0: i32,
        x1: i32,
        y1: i32,
        z1: i32,
        state: u32,
    ) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                for z in z0..=z1 {
                    self.place_block(p, chunk_bb, b, x, y, z, state);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn gen_maybe_box(
        &mut self,
        p: &Piece,
        chunk_bb: &BBox,
        b: &MineshaftBlocks,
        rng: &mut WorldgenRandom,
        prob: f32,
        x0: i32,
        y0: i32,
        z0: i32,
        x1: i32,
        y1: i32,
        z1: i32,
        edge: u32,
        fill: u32,
        has_to_be_inside: bool,
    ) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                for z in z0..=z1 {
                    if rng.next_f32() <= prob
                        && (!has_to_be_inside || self.is_interior(p, x, y, z, chunk_bb))
                    {
                        let st = if y != y0 && y != y1 && x != x0 && x != x1 && z != z0 && z != z1 {
                            fill
                        } else {
                            edge
                        };
                        self.place_block(p, chunk_bb, b, x, y, z, st);
                    }
                }
            }
        }
    }

    fn is_in_invalid_location(&self, p: &Piece, chunk_bb: &BBox, b: &MineshaftBlocks) -> bool {
        let regs = GameRegistries::global();
        let x0 = (p.bb.min_x - 1).max(chunk_bb.min_x);
        let y0 = (p.bb.min_y - 1).max(chunk_bb.min_y);
        let z0 = (p.bb.min_z - 1).max(chunk_bb.min_z);
        let x1 = (p.bb.max_x + 1).min(chunk_bb.max_x);
        let y1 = (p.bb.max_y + 1).min(chunk_bb.max_y);
        let z1 = (p.bb.max_z + 1).min(chunk_bb.max_z);
        if self.get_biome((x0 + x1) / 2, (y0 + y1) / 2, (z0 + z1) / 2) == b.deep_dark_biome {
            return true;
        }
        for x in x0..=x1 {
            for z in z0..=z1 {
                if regs.is_fluid_state(self.get(x, y0, z))
                    || regs.is_fluid_state(self.get(x, y1, z))
                {
                    return true;
                }
            }
        }
        for x in x0..=x1 {
            for y in y0..=y1 {
                if regs.is_fluid_state(self.get(x, y, z0))
                    || regs.is_fluid_state(self.get(x, y, z1))
                {
                    return true;
                }
            }
        }
        for z in z0..=z1 {
            for y in y0..=y1 {
                if regs.is_fluid_state(self.get(x0, y, z))
                    || regs.is_fluid_state(self.get(x1, y, z))
                {
                    return true;
                }
            }
        }
        false
    }

    fn set_planks(
        &mut self,
        p: &Piece,
        chunk_bb: &BBox,
        b: &MineshaftBlocks,
        x: i32,
        y: i32,
        z: i32,
    ) {
        if self.is_interior(p, x, y, z, chunk_bb) {
            let (wx, wy, wz) = p.world_pos(x, y, z);
            if !b.is_solid(self.get(wx, wy, wz)) {
                self.set(wx, wy, wz, b.oak_planks);
            }
        }
    }

    fn fill_pillar_or_chain(
        &mut self,
        p: &Piece,
        chunk_bb: &BBox,
        b: &MineshaftBlocks,
        x: i32,
        y: i32,
        z: i32,
    ) {
        let (wx, wy, wz) = p.world_pos(x, y, z);
        if !chunk_bb.is_inside(wx, wy, wz) {
            return;
        }
        let regs = GameRegistries::global();
        let mut dist = 1;
        let mut check_below = true;
        let mut check_above = true;
        while check_below || check_above {
            if check_below {
                let by = wy - dist;
                let s = self.get(wx, by, wz);
                let empty_below = (b.is_air(s) || regs.is_fluid_state(s)) && s != b.lava;
                if !empty_below && b.is_solid(s) {
                    for py in (by + 1)..wy {
                        self.set(wx, py, wz, b.oak_log);
                    }
                    return;
                }
                check_below = dist <= 20 && empty_below && by > self.min_y + 1;
            }
            if check_above {
                let ay = wy + dist;
                let s = self.get(wx, ay, wz);
                let empty_above = b.is_air(s) || regs.is_fluid_state(s);
                if !empty_above && b.is_solid(s) && !b.falling_blocks.contains(&s) {
                    self.set(wx, wy + 1, wz, b.oak_fence);
                    for py in (wy + 2)..ay {
                        self.set(wx, py, wz, b.iron_chain);
                    }
                    return;
                }
                check_above = dist <= 50 && empty_above && ay < self.max_y;
            }
            dist += 1;
        }
    }
}

fn post_process_piece(
    w: &mut MsGrid<'_>,
    p: &mut Piece,
    chunk_bb: &BBox,
    rng: &mut WorldgenRandom,
    b: &MineshaftBlocks,
) {
    if w.is_in_invalid_location(p, chunk_bb, b) {
        return;
    }
    let bb = p.bb;
    match p.kind.clone() {
        PieceKind::Room { entrances } => {
            w.gen_box(
                p,
                chunk_bb,
                b,
                bb.min_x,
                bb.min_y + 1,
                bb.min_z,
                bb.max_x,
                (bb.min_y + 3).min(bb.max_y),
                bb.max_z,
                b.cave_air,
            );
            for e in entrances {
                w.gen_box(
                    p,
                    chunk_bb,
                    b,
                    e.min_x,
                    e.max_y - 2,
                    e.min_z,
                    e.max_x,
                    e.max_y,
                    e.max_z,
                    b.cave_air,
                );
            }
            // generateUpperHalfSphere
            let x0 = bb.min_x;
            let y0 = bb.min_y + 4;
            let z0 = bb.min_z;
            let x1 = bb.max_x;
            let y1 = bb.max_y;
            let z1 = bb.max_z;
            let xs = f64::from(x1 - x0 + 1);
            let ys = f64::from(y1 - y0 + 1);
            let zs = f64::from(z1 - z0 + 1);
            let cx = f64::from(x0) + xs / 2.0;
            let cz = f64::from(z0) + zs / 2.0;
            for y in y0..=y1 {
                let yd = f64::from(y - y0) / ys;
                for x in x0..=x1 {
                    let xd = (f64::from(x) - cx) / (xs * 0.5);
                    for z in z0..=z1 {
                        let zd = (f64::from(z) - cz) / (zs * 0.5);
                        if xd * xd + yd * yd + zd * zd <= 1.05 {
                            w.place_block(p, chunk_bb, b, x, y, z, b.cave_air);
                        }
                    }
                }
            }
        }
        PieceKind::Corridor {
            has_rails,
            spider_corridor,
            mut has_placed_spider,
            num_sections,
        } => {
            let length = num_sections * 5 - 1;
            w.gen_box(p, chunk_bb, b, 0, 0, 0, 2, 1, length, b.cave_air);
            w.gen_maybe_box(
                p, chunk_bb, b, rng, 0.8, 0, 2, 0, 2, 2, length, b.cave_air, b.cave_air, false,
            );
            if spider_corridor {
                w.gen_maybe_box(
                    p, chunk_bb, b, rng, 0.6, 0, 0, 0, 2, 1, length, b.cobweb, b.cave_air, true,
                );
            }
            for sec in 0..num_sections {
                let z = 2 + sec * 5;
                // placeSupport
                let supporting = (0..=2).all(|x| {
                    let (wx, wy, wz) = p.world_pos(x, 3, z);
                    chunk_bb.is_inside(wx, wy, wz) && !b.is_air(w.get(wx, wy, wz))
                });
                if supporting {
                    let fw = b.oriented_fence_side(p.orientation, true);
                    let fe = b.oriented_fence_side(p.orientation, false);
                    w.gen_box(p, chunk_bb, b, 0, 0, z, 0, 1, z, fw);
                    w.gen_box(p, chunk_bb, b, 2, 0, z, 2, 1, z, fe);
                    if rng.next_u32_bounded(4) == 0 {
                        w.place_block(p, chunk_bb, b, 0, 2, z, b.oak_planks);
                        w.place_block(p, chunk_bb, b, 2, 2, z, b.oak_planks);
                    } else {
                        w.gen_box(p, chunk_bb, b, 0, 2, z, 2, 2, z, b.oak_planks);
                        if rng.next_f32() < 0.05 {
                            w.place_block(
                                p,
                                chunk_bb,
                                b,
                                1,
                                2,
                                z - 1,
                                b.oriented_torch(p.orientation, true),
                            );
                        }
                        if rng.next_f32() < 0.05 {
                            w.place_block(
                                p,
                                chunk_bb,
                                b,
                                1,
                                2,
                                z + 1,
                                b.oriented_torch(p.orientation, false),
                            );
                        }
                    }
                }
                // maybePlaceCobWeb x8
                for &(cx, cz, prob) in &[
                    (0, z - 1, 0.1_f32),
                    (2, z - 1, 0.1),
                    (0, z + 1, 0.1),
                    (2, z + 1, 0.1),
                    (0, z - 2, 0.05),
                    (2, z - 2, 0.05),
                    (0, z + 2, 0.05),
                    (2, z + 2, 0.05),
                ] {
                    if w.is_interior(p, cx, 2, cz, chunk_bb) && rng.next_f32() < prob {
                        let (wx, wy, wz) = p.world_pos(cx, 2, cz);
                        let mut sturdy = 0;
                        for (dx, dy, dz) in [
                            (0, -1, 0),
                            (0, 1, 0),
                            (0, 0, -1),
                            (0, 0, 1),
                            (-1, 0, 0),
                            (1, 0, 0),
                        ] {
                            if chunk_bb.is_inside(wx + dx, wy + dy, wz + dz)
                                && b.is_solid(w.get(wx + dx, wy + dy, wz + dz))
                            {
                                sturdy += 1;
                                if sturdy >= 2 {
                                    w.place_block(p, chunk_bb, b, cx, 2, cz, b.cobweb);
                                    break;
                                }
                            }
                        }
                    }
                }
                // createChest x2
                for &(cx, cz) in &[(2, z - 1), (0, z + 1)] {
                    if rng.next_u32_bounded(100) == 0 {
                        let (wx, wy, wz) = p.world_pos(cx, 0, cz);
                        if chunk_bb.is_inside(wx, wy, wz)
                            && b.is_air(w.get(wx, wy, wz))
                            && !b.is_air(w.get(wx, wy - 1, wz))
                        {
                            let rail = b.oriented_rail(p.orientation, rng.next_bool());
                            w.place_block(p, chunk_bb, b, cx, 0, cz, rail);
                            let _ = rng.next_i64(); // loot seed
                        }
                    }
                }
                if spider_corridor && !has_placed_spider {
                    let nz = z - 1 + rng.next_u32_bounded(3) as i32;
                    let (wx, wy, wz) = p.world_pos(1, 0, nz);
                    if chunk_bb.is_inside(wx, wy, wz) && w.is_interior(p, 1, 0, nz, chunk_bb) {
                        has_placed_spider = true;
                        w.set(wx, wy, wz, b.spawner);
                    }
                }
            }
            if let PieceKind::Corridor {
                has_placed_spider: ref mut hps,
                ..
            } = p.kind
            {
                *hps = has_placed_spider;
            }
            for x in 0..=2 {
                for z in 0..=length {
                    w.set_planks(p, chunk_bb, b, x, -1, z);
                }
            }
            for &pz in &[2, length - 2] {
                if pz == length - 2 && num_sections <= 1 {
                    continue;
                }
                let (wx0, wy0, wz0) = p.world_pos(0, -1, pz);
                if chunk_bb.is_inside(wx0, wy0, wz0) && w.get(wx0, wy0, wz0) == b.oak_planks {
                    w.fill_pillar_or_chain(p, chunk_bb, b, 0, -1, pz);
                }
                let (wx2, wy2, wz2) = p.world_pos(2, -1, pz);
                if chunk_bb.is_inside(wx2, wy2, wz2) && w.get(wx2, wy2, wz2) == b.oak_planks {
                    w.fill_pillar_or_chain(p, chunk_bb, b, 2, -1, pz);
                }
            }
            if has_rails {
                let rail = b.oriented_rail(p.orientation, true);
                for z in 0..=length {
                    let (wx, wy, wz) = p.world_pos(1, -1, z);
                    let floor = if chunk_bb.is_inside(wx, wy, wz) {
                        w.get(wx, wy, wz)
                    } else {
                        0
                    };
                    if !b.is_air(floor) && b.is_solid(floor) {
                        let prob = if w.is_interior(p, 1, 0, z, chunk_bb) {
                            0.7
                        } else {
                            0.9
                        };
                        if rng.next_f32() < prob {
                            w.place_block(p, chunk_bb, b, 1, 0, z, rail);
                        }
                    }
                }
            }
        }
        PieceKind::Crossing { is_two_floored, .. } => {
            if is_two_floored {
                w.gen_box(
                    p,
                    chunk_bb,
                    b,
                    bb.min_x + 1,
                    bb.min_y,
                    bb.min_z,
                    bb.max_x - 1,
                    bb.min_y + 2,
                    bb.max_z,
                    b.cave_air,
                );
                w.gen_box(
                    p,
                    chunk_bb,
                    b,
                    bb.min_x,
                    bb.min_y,
                    bb.min_z + 1,
                    bb.max_x,
                    bb.min_y + 2,
                    bb.max_z - 1,
                    b.cave_air,
                );
                w.gen_box(
                    p,
                    chunk_bb,
                    b,
                    bb.min_x + 1,
                    bb.max_y - 2,
                    bb.min_z,
                    bb.max_x - 1,
                    bb.max_y,
                    bb.max_z,
                    b.cave_air,
                );
                w.gen_box(
                    p,
                    chunk_bb,
                    b,
                    bb.min_x,
                    bb.max_y - 2,
                    bb.min_z + 1,
                    bb.max_x,
                    bb.max_y,
                    bb.max_z - 1,
                    b.cave_air,
                );
                w.gen_box(
                    p,
                    chunk_bb,
                    b,
                    bb.min_x + 1,
                    bb.min_y + 3,
                    bb.min_z + 1,
                    bb.max_x - 1,
                    bb.min_y + 3,
                    bb.max_z - 1,
                    b.cave_air,
                );
            } else {
                w.gen_box(
                    p,
                    chunk_bb,
                    b,
                    bb.min_x + 1,
                    bb.min_y,
                    bb.min_z,
                    bb.max_x - 1,
                    bb.max_y,
                    bb.max_z,
                    b.cave_air,
                );
                w.gen_box(
                    p,
                    chunk_bb,
                    b,
                    bb.min_x,
                    bb.min_y,
                    bb.min_z + 1,
                    bb.max_x,
                    bb.max_y,
                    bb.max_z - 1,
                    b.cave_air,
                );
            }
            for &(px, pz) in &[
                (bb.min_x + 1, bb.min_z + 1),
                (bb.min_x + 1, bb.max_z - 1),
                (bb.max_x - 1, bb.min_z + 1),
                (bb.max_x - 1, bb.max_z - 1),
            ] {
                if chunk_bb.is_inside(px, bb.max_y + 1, pz)
                    && !b.is_air(w.get(px, bb.max_y + 1, pz))
                {
                    w.gen_box(
                        p,
                        chunk_bb,
                        b,
                        px,
                        bb.min_y,
                        pz,
                        px,
                        bb.max_y,
                        pz,
                        b.oak_planks,
                    );
                }
            }
            for x in bb.min_x..=bb.max_x {
                for z in bb.min_z..=bb.max_z {
                    w.set_planks(p, chunk_bb, b, x, bb.min_y - 1, z);
                }
            }
        }
        PieceKind::Stairs => {
            w.gen_box(p, chunk_bb, b, 0, 5, 0, 2, 7, 1, b.cave_air);
            w.gen_box(p, chunk_bb, b, 0, 0, 7, 2, 2, 8, b.cave_air);
            for i in 0..5 {
                w.gen_box(
                    p,
                    chunk_bb,
                    b,
                    0,
                    5 - i - i32::from(i < 4),
                    2 + i,
                    2,
                    7 - i,
                    2 + i,
                    b.cave_air,
                );
            }
        }
    }
}

/// Pre-collected overlapping Mineshafts for a 3x3 decorated neighborhood.
pub struct PreparedMineshafts {
    shafts: Vec<(BBox, Vec<Piece>)>,
    blocks: &'static MineshaftBlocks,
}

impl PreparedMineshafts {
    pub fn collect(
        seed: i64,
        center_pos: ChunkPos,
        min_y: i32,
        height: i32,
        sea_level: i32,
    ) -> Self {
        Self::collect_with_radius(seed, center_pos, min_y, height, sea_level, 1)
    }

    /// Collects all overlapping Mineshafts for a single chunk `pos` (no 3×3 expansion).
    pub fn collect_for_chunk(
        seed: i64,
        pos: ChunkPos,
        min_y: i32,
        height: i32,
        sea_level: i32,
    ) -> Self {
        Self::collect_with_radius(seed, pos, min_y, height, sea_level, 0)
    }

    fn collect_with_radius(
        seed: i64,
        center_pos: ChunkPos,
        min_y: i32,
        height: i32,
        sea_level: i32,
        decor_radius: i32,
    ) -> Self {
        let grid_bb = BBox::new(
            (center_pos.x - decor_radius) * 16,
            min_y,
            (center_pos.z - decor_radius) * 16,
            (center_pos.x + decor_radius) * 16 + 15,
            min_y + height - 1,
            (center_pos.z + decor_radius) * 16 + 15,
        );
        let search_r = 8 + decor_radius;
        let mut shafts: Vec<(BBox, Vec<Piece>)> = Vec::new();
        for scz in (center_pos.z - search_r)..=(center_pos.z + search_r) {
            for scx in (center_pos.x - search_r)..=(center_pos.x + search_r) {
                let mut rng = WorldgenRandom::new_legacy(0);
                rng.set_large_feature_seed(seed, scx, scz);
                if rng.next_f64() >= 0.004 {
                    continue;
                }
                let (enc, pieces) =
                    MineshaftBuilder::build_normal(seed, scx, scz, sea_level, min_y);
                if enc.intersects(&grid_bb) {
                    shafts.push((enc, pieces));
                }
            }
        }
        Self {
            shafts,
            blocks: MineshaftBlocks::get(),
        }
    }

    pub fn apply_chunk(
        &mut self,
        seed: i64,
        center_pos: ChunkPos,
        min_y: i32,
        height: i32,
        grid: &mut [Chunk],
        cx: i32,
        cz: i32,
    ) {
        if self.shafts.is_empty() {
            return;
        }
        let mut w = MsGrid::new(seed, center_pos, min_y, height, grid);
        let chunk_bb = BBox::new(
            cx * 16,
            min_y,
            cz * 16,
            cx * 16 + 15,
            min_y + height - 1,
            cz * 16 + 15,
        );
        let mut rng = WorldgenRandom::new_xoroshiro(0);
        let dec_seed = rng.set_decoration_seed(seed, cx * 16, cz * 16);
        rng.set_feature_seed(dec_seed, 1, 3);
        for (enc, pieces) in &mut self.shafts {
            if !enc.intersects(&chunk_bb) {
                continue;
            }
            for p in pieces.iter_mut() {
                if p.bb.intersects(&chunk_bb) {
                    post_process_piece(&mut w, p, &chunk_bb, &mut rng, self.blocks);
                }
            }
        }
    }
}

/// Applies all overlapping Paper 26.3 Overworld Mineshafts (`minecraft:mineshaft`, step 3)
/// across the 3x3 decorated chunks inside a 5x5 terrain grid centered on `center_pos`.
pub fn apply_overworld_mineshafts(
    seed: i64,
    center_pos: ChunkPos,
    min_y: i32,
    height: i32,
    sea_level: i32,
    grid: &mut [Chunk],
) {
    let mut prepared = PreparedMineshafts::collect(seed, center_pos, min_y, height, sea_level);
    for dz in -1..=1 {
        for dx in -1..=1 {
            prepared.apply_chunk(
                seed,
                center_pos,
                min_y,
                height,
                grid,
                center_pos.x + dx,
                center_pos.z + dz,
            );
        }
    }
}
