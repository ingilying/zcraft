#![allow(clippy::too_many_arguments, clippy::needless_range_loop)]
//! Exact Paper 26.3 `NetherFortressStructure` & `NetherFortressPieces` (`step 7: UNDERGROUND_DECORATION`).

use crate::core::{BlockStateTable, ChunkPos, GameRegistries};

use super::chunk::Chunk;
use super::noise::WorldgenRandom;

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dir {
    North,
    East,
    South,
    West,
}

impl Dir {
    fn from_horizontal_rng(rng: &mut WorldgenRandom) -> Self {
        match rng.next_u32_bounded(4) {
            0 => Self::North,
            1 => Self::East,
            2 => Self::South,
            _ => Self::West,
        }
    }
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
    fn make(x: i32, y: i32, z: i32, dir: Dir, w: i32, h: i32, d: i32) -> Self {
        match dir {
            Dir::North | Dir::South => Self {
                min_x: x,
                min_y: y,
                min_z: z,
                max_x: x + w - 1,
                max_y: y + h - 1,
                max_z: z + d - 1,
            },
            Dir::West | Dir::East => Self {
                min_x: x,
                min_y: y,
                min_z: z,
                max_x: x + d - 1,
                max_y: y + h - 1,
                max_z: z + w - 1,
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn orient(
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        x_off: i32,
        y_off: i32,
        z_off: i32,
        w: i32,
        h: i32,
        d: i32,
        dir: Dir,
    ) -> Self {
        match dir {
            Dir::North => Self {
                min_x: foot_x + x_off,
                min_y: foot_y + y_off,
                min_z: foot_z - d + 1 + z_off,
                max_x: foot_x + w - 1 + x_off,
                max_y: foot_y + h - 1 + y_off,
                max_z: foot_z + z_off,
            },
            Dir::South => Self {
                min_x: foot_x + x_off,
                min_y: foot_y + y_off,
                min_z: foot_z + z_off,
                max_x: foot_x + w - 1 + x_off,
                max_y: foot_y + h - 1 + y_off,
                max_z: foot_z + d - 1 + z_off,
            },
            Dir::West => Self {
                min_x: foot_x - d + 1 + z_off,
                min_y: foot_y + y_off,
                min_z: foot_z + x_off,
                max_x: foot_x + z_off,
                max_y: foot_y + h - 1 + y_off,
                max_z: foot_z + w - 1 + x_off,
            },
            Dir::East => Self {
                min_x: foot_x + z_off,
                min_y: foot_y + y_off,
                min_z: foot_z + x_off,
                max_x: foot_x + d - 1 + z_off,
                max_y: foot_y + h - 1 + y_off,
                max_z: foot_z + w - 1 + x_off,
            },
        }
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

    #[inline]
    fn y_span(&self) -> i32 {
        self.max_y - self.min_y + 1
    }

    fn move_y(&mut self, dy: i32) {
        self.min_y += dy;
        self.max_y += dy;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PieceKind {
    BridgeStraight,
    BridgeCrossing,
    RoomCrossing,
    StairsRoom,
    MonsterThrone,
    CastleEntrance,
    CastleSmallCorridor,
    CastleSmallCorridorCrossing,
    CastleSmallCorridorRightTurn,
    CastleSmallCorridorLeftTurn,
    CastleCorridorStairs,
    CastleCorridorTBalcony,
    CastleStalkRoom,
    BridgeEndFiller,
}

#[derive(Clone, Copy)]
struct PieceWeight {
    kind: PieceKind,
    weight: i32,
    place_count: i32,
    max_place_count: i32,
    allow_in_row: bool,
}

impl PieceWeight {
    const fn new(kind: PieceKind, weight: i32, max_place_count: i32, allow_in_row: bool) -> Self {
        Self {
            kind,
            weight,
            place_count: 0,
            max_place_count,
            allow_in_row,
        }
    }

    fn is_valid(&self) -> bool {
        self.max_place_count == 0 || self.place_count < self.max_place_count
    }
}

#[derive(Clone, Debug)]
struct Piece {
    kind: PieceKind,
    gen_depth: i32,
    bb: BBox,
    dir: Dir,
    self_seed: i32,
    needs_chest: bool,
    placed_spawner: bool,
}

impl Piece {
    #[inline]
    fn world_pos(&self, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
        let wx = match self.dir {
            Dir::North | Dir::South => self.bb.min_x + x,
            Dir::West => self.bb.max_x - z,
            Dir::East => self.bb.min_x + z,
        };
        let wy = self.bb.min_y + y;
        let wz = match self.dir {
            Dir::North => self.bb.max_z - z,
            Dir::South => self.bb.min_z + z,
            Dir::West | Dir::East => self.bb.min_z + x,
        };
        (wx, wy, wz)
    }
}

struct FortressBuilder {
    start_min_x: i32,
    start_min_z: i32,
    previous_piece: Option<PieceKind>,
    available_bridge: Vec<PieceWeight>,
    available_castle: Vec<PieceWeight>,
    pieces: Vec<Piece>,
    pending: Vec<usize>,
}

impl FortressBuilder {
    fn new(rng: &mut WorldgenRandom, west: i32, north: i32) -> Self {
        let dir = Dir::from_horizontal_rng(rng);
        let bb = BBox::make(west, 64, north, dir, 19, 10, 19);
        let start = Piece {
            kind: PieceKind::BridgeCrossing,
            gen_depth: 0,
            bb,
            dir,
            self_seed: 0,
            needs_chest: false,
            placed_spawner: false,
        };
        let available_bridge = vec![
            PieceWeight::new(PieceKind::BridgeStraight, 30, 0, true),
            PieceWeight::new(PieceKind::BridgeCrossing, 10, 4, false),
            PieceWeight::new(PieceKind::RoomCrossing, 10, 4, false),
            PieceWeight::new(PieceKind::StairsRoom, 10, 3, false),
            PieceWeight::new(PieceKind::MonsterThrone, 5, 2, false),
            PieceWeight::new(PieceKind::CastleEntrance, 5, 1, false),
        ];
        let available_castle = vec![
            PieceWeight::new(PieceKind::CastleSmallCorridor, 25, 0, true),
            PieceWeight::new(PieceKind::CastleSmallCorridorCrossing, 15, 5, false),
            PieceWeight::new(PieceKind::CastleSmallCorridorRightTurn, 5, 10, false),
            PieceWeight::new(PieceKind::CastleSmallCorridorLeftTurn, 5, 10, false),
            PieceWeight::new(PieceKind::CastleCorridorStairs, 10, 3, true),
            PieceWeight::new(PieceKind::CastleCorridorTBalcony, 7, 2, false),
            PieceWeight::new(PieceKind::CastleStalkRoom, 5, 2, false),
        ];
        Self {
            start_min_x: bb.min_x,
            start_min_z: bb.min_z,
            previous_piece: None,
            available_bridge,
            available_castle,
            pieces: vec![start],
            pending: Vec::new(),
        }
    }

    fn has_collision(&self, bb: &BBox) -> bool {
        self.pieces.iter().any(|p| p.bb.intersects(bb))
    }

    fn try_create_piece(
        &self,
        kind: PieceKind,
        rng: &mut WorldgenRandom,
        fx: i32,
        fy: i32,
        fz: i32,
        dir: Dir,
        depth: i32,
    ) -> Option<Piece> {
        let (x_off, y_off, w, h, d) = match kind {
            PieceKind::BridgeStraight => (-1, -3, 5, 10, 19),
            PieceKind::BridgeCrossing => (-8, -3, 19, 10, 19),
            PieceKind::RoomCrossing => (-2, 0, 7, 9, 7),
            PieceKind::StairsRoom => (-2, 0, 7, 11, 7),
            PieceKind::MonsterThrone => (-2, 0, 7, 8, 9),
            PieceKind::CastleEntrance => (-5, -3, 13, 14, 13),
            PieceKind::CastleSmallCorridor => (-1, 0, 5, 7, 5),
            PieceKind::CastleSmallCorridorCrossing => (-1, 0, 5, 7, 5),
            PieceKind::CastleSmallCorridorRightTurn => (-1, 0, 5, 7, 5),
            PieceKind::CastleSmallCorridorLeftTurn => (-1, 0, 5, 7, 5),
            PieceKind::CastleCorridorStairs => (-1, -7, 5, 14, 10),
            PieceKind::CastleCorridorTBalcony => (-3, 0, 9, 7, 9),
            PieceKind::CastleStalkRoom => (-5, -3, 13, 14, 13),
            PieceKind::BridgeEndFiller => (-1, -3, 5, 10, 8),
        };
        let bb = BBox::orient(fx, fy, fz, x_off, y_off, 0, w, h, d, dir);
        if bb.min_y <= 10 || self.has_collision(&bb) {
            return None;
        }
        let self_seed = if kind == PieceKind::BridgeEndFiller {
            rng.next_i32()
        } else {
            0
        };
        let needs_chest = matches!(
            kind,
            PieceKind::CastleSmallCorridorLeftTurn | PieceKind::CastleSmallCorridorRightTurn
        ) && rng.next_u32_bounded(3) == 0;
        Some(Piece {
            kind,
            gen_depth: depth,
            bb,
            dir,
            self_seed,
            needs_chest,
            placed_spawner: false,
        })
    }

    fn generate_piece(
        &mut self,
        is_castle: bool,
        rng: &mut WorldgenRandom,
        fx: i32,
        fy: i32,
        fz: i32,
        dir: Dir,
        depth: i32,
    ) -> Option<Piece> {
        let list = if is_castle {
            &self.available_castle
        } else {
            &self.available_bridge
        };
        let mut has_any = false;
        let mut total_weight = 0i32;
        for pw in list {
            if pw.max_place_count > 0 && pw.place_count < pw.max_place_count {
                has_any = true;
            }
            total_weight += pw.weight;
        }
        let do_stuff = has_any && total_weight > 0 && depth <= 30;
        let mut attempts = 0;
        while attempts < 5 && do_stuff {
            attempts += 1;
            let mut sel = rng.next_u32_bounded(total_weight as u32) as i32;
            let list_len = if is_castle {
                self.available_castle.len()
            } else {
                self.available_bridge.len()
            };
            for idx in 0..list_len {
                let pw = if is_castle {
                    self.available_castle[idx]
                } else {
                    self.available_bridge[idx]
                };
                sel -= pw.weight;
                if sel < 0 {
                    if !pw.is_valid() || (self.previous_piece == Some(pw.kind) && !pw.allow_in_row)
                    {
                        break;
                    }
                    if let Some(piece) = self.try_create_piece(pw.kind, rng, fx, fy, fz, dir, depth)
                    {
                        let list_mut = if is_castle {
                            &mut self.available_castle
                        } else {
                            &mut self.available_bridge
                        };
                        list_mut[idx].place_count += 1;
                        self.previous_piece = Some(pw.kind);
                        if !list_mut[idx].is_valid() {
                            list_mut.remove(idx);
                        }
                        return Some(piece);
                    }
                }
            }
        }
        self.try_create_piece(PieceKind::BridgeEndFiller, rng, fx, fy, fz, dir, depth)
    }

    fn generate_and_add(
        &mut self,
        rng: &mut WorldgenRandom,
        fx: i32,
        fy: i32,
        fz: i32,
        dir: Dir,
        depth: i32,
        is_castle: bool,
    ) {
        if (fx - self.start_min_x).abs() <= 112 && (fz - self.start_min_z).abs() <= 112 {
            if let Some(piece) = self.generate_piece(is_castle, rng, fx, fy, fz, dir, depth + 1) {
                let idx = self.pieces.len();
                self.pieces.push(piece);
                self.pending.push(idx);
            }
        } else {
            // Note: Paper calls BridgeEndFiller.createPiece(...) and discards it (still consumes RNG if valid!)
            let _ = self.try_create_piece(PieceKind::BridgeEndFiller, rng, fx, fy, fz, dir, depth);
        }
    }

    fn child_forward(
        &mut self,
        parent: &Piece,
        rng: &mut WorldgenRandom,
        x_off: i32,
        y_off: i32,
        is_castle: bool,
    ) {
        let (fx, fy, fz) = match parent.dir {
            Dir::North => (
                parent.bb.min_x + x_off,
                parent.bb.min_y + y_off,
                parent.bb.min_z - 1,
            ),
            Dir::South => (
                parent.bb.min_x + x_off,
                parent.bb.min_y + y_off,
                parent.bb.max_z + 1,
            ),
            Dir::West => (
                parent.bb.min_x - 1,
                parent.bb.min_y + y_off,
                parent.bb.min_z + x_off,
            ),
            Dir::East => (
                parent.bb.max_x + 1,
                parent.bb.min_y + y_off,
                parent.bb.min_z + x_off,
            ),
        };
        self.generate_and_add(rng, fx, fy, fz, parent.dir, parent.gen_depth, is_castle);
    }

    fn child_left(
        &mut self,
        parent: &Piece,
        rng: &mut WorldgenRandom,
        y_off: i32,
        z_off: i32,
        is_castle: bool,
    ) {
        let (fx, fy, fz, dir) = match parent.dir {
            Dir::North | Dir::South => (
                parent.bb.min_x - 1,
                parent.bb.min_y + y_off,
                parent.bb.min_z + z_off,
                Dir::West,
            ),
            Dir::West | Dir::East => (
                parent.bb.min_x + z_off,
                parent.bb.min_y + y_off,
                parent.bb.min_z - 1,
                Dir::North,
            ),
        };
        self.generate_and_add(rng, fx, fy, fz, dir, parent.gen_depth, is_castle);
    }

    fn child_right(
        &mut self,
        parent: &Piece,
        rng: &mut WorldgenRandom,
        y_off: i32,
        z_off: i32,
        is_castle: bool,
    ) {
        let (fx, fy, fz, dir) = match parent.dir {
            Dir::North | Dir::South => (
                parent.bb.max_x + 1,
                parent.bb.min_y + y_off,
                parent.bb.min_z + z_off,
                Dir::East,
            ),
            Dir::West | Dir::East => (
                parent.bb.min_x + z_off,
                parent.bb.min_y + y_off,
                parent.bb.max_z + 1,
                Dir::South,
            ),
        };
        self.generate_and_add(rng, fx, fy, fz, dir, parent.gen_depth, is_castle);
    }

    fn add_children(&mut self, piece_idx: usize, rng: &mut WorldgenRandom) {
        let p = self.pieces[piece_idx].clone();
        match p.kind {
            PieceKind::BridgeCrossing => {
                self.child_forward(&p, rng, 8, 3, false);
                self.child_left(&p, rng, 3, 8, false);
                self.child_right(&p, rng, 3, 8, false);
            }
            PieceKind::BridgeStraight => {
                self.child_forward(&p, rng, 1, 3, false);
            }
            PieceKind::RoomCrossing => {
                self.child_forward(&p, rng, 2, 0, false);
                self.child_left(&p, rng, 0, 2, false);
                self.child_right(&p, rng, 0, 2, false);
            }
            PieceKind::StairsRoom => {
                self.child_right(&p, rng, 6, 2, false);
            }
            PieceKind::CastleEntrance => {
                self.child_forward(&p, rng, 5, 3, true);
            }
            PieceKind::CastleSmallCorridor => {
                self.child_forward(&p, rng, 1, 0, true);
            }
            PieceKind::CastleSmallCorridorCrossing => {
                self.child_forward(&p, rng, 1, 0, true);
                self.child_left(&p, rng, 0, 1, true);
                self.child_right(&p, rng, 0, 1, true);
            }
            PieceKind::CastleSmallCorridorLeftTurn => {
                self.child_left(&p, rng, 0, 1, true);
            }
            PieceKind::CastleSmallCorridorRightTurn => {
                self.child_right(&p, rng, 0, 1, true);
            }
            PieceKind::CastleCorridorStairs => {
                self.child_forward(&p, rng, 1, 0, true);
            }
            PieceKind::CastleCorridorTBalcony => {
                let z_off = if matches!(p.dir, Dir::West | Dir::North) {
                    5
                } else {
                    1
                };
                let left_castle = rng.next_u32_bounded(8) > 0;
                self.child_left(&p, rng, 0, z_off, left_castle);
                let right_castle = rng.next_u32_bounded(8) > 0;
                self.child_right(&p, rng, 0, z_off, right_castle);
            }
            PieceKind::CastleStalkRoom => {
                self.child_forward(&p, rng, 5, 3, true);
                self.child_forward(&p, rng, 5, 11, true);
            }
            PieceKind::MonsterThrone | PieceKind::BridgeEndFiller => {}
        }
    }

    fn build(seed: i64, start_cx: i32, start_cz: i32) -> (BBox, Vec<Piece>) {
        let mut rng = WorldgenRandom::new_legacy(0);
        rng.set_large_feature_seed(seed, start_cx, start_cz);
        let mut b = Self::new(&mut rng, start_cx * 16 + 2, start_cz * 16 + 2);
        b.add_children(0, &mut rng);
        while !b.pending.is_empty() {
            let pick = rng.next_u32_bounded(b.pending.len() as u32) as usize;
            let idx = b.pending.remove(pick);
            b.add_children(idx, &mut rng);
        }
        // moveInsideHeights(rng, 48, 70)
        let mut enc = b.pieces[0].bb;
        for p in &b.pieces[1..] {
            enc.min_x = enc.min_x.min(p.bb.min_x);
            enc.min_y = enc.min_y.min(p.bb.min_y);
            enc.min_z = enc.min_z.min(p.bb.min_z);
            enc.max_x = enc.max_x.max(p.bb.max_x);
            enc.max_y = enc.max_y.max(p.bb.max_y);
            enc.max_z = enc.max_z.max(p.bb.max_z);
        }
        let span = 70 - 48 + 1 - enc.y_span();
        let y0 = if span > 1 {
            48 + rng.next_u32_bounded(span as u32) as i32
        } else {
            48
        };
        let dy = y0 - enc.min_y;
        enc.move_y(dy);
        for p in &mut b.pieces {
            p.bb.move_y(dy);
        }
        (enc, b.pieces)
    }
}

struct FortressBlocks {
    air: u32,
    lava: u32,
    water: u32,
    nether_bricks: u32,
    soul_sand: u32,
    nether_wart: u32,
    spawner: u32,
    /// `nether_brick_fence` indexed by `(north<<3)|(east<<2)|(south<<1)|west`
    fence: [u32; 16],
    /// `nether_brick_stairs` indexed by `Dir` (N=0, E=1, S=2, W=3)
    stairs: [u32; 4],
    /// `chest` indexed by `Dir` (N=0, E=1, S=2, W=3)
    chest: [u32; 4],
}

impl FortressBlocks {
    fn get() -> &'static Self {
        static CACHE: std::sync::OnceLock<FortressBlocks> = std::sync::OnceLock::new();
        CACHE.get_or_init(Self::load)
    }

    fn load() -> Self {
        let tf = |b: bool| if b { "true" } else { "false" };
        let mut fence = [0u32; 16];
        for m in 0..16usize {
            fence[m] = st_props(
                "minecraft:nether_brick_fence",
                &[
                    ("north", tf((m & 8) != 0)),
                    ("east", tf((m & 4) != 0)),
                    ("south", tf((m & 2) != 0)),
                    ("west", tf((m & 1) != 0)),
                    ("waterlogged", "false"),
                ],
            );
        }
        let dirs = ["north", "east", "south", "west"];
        let mut stairs = [0u32; 4];
        let mut chest = [0u32; 4];
        for (i, d) in dirs.iter().enumerate() {
            stairs[i] = st_props(
                "minecraft:nether_brick_stairs",
                &[
                    ("facing", d),
                    ("half", "bottom"),
                    ("shape", "straight"),
                    ("waterlogged", "false"),
                ],
            );
            chest[i] = st_props(
                "minecraft:chest",
                &[("facing", d), ("type", "single"), ("waterlogged", "false")],
            );
        }
        Self {
            air: 0,
            lava: st("minecraft:lava"),
            water: st("minecraft:water"),
            nether_bricks: st("minecraft:nether_bricks"),
            soul_sand: st("minecraft:soul_sand"),
            nether_wart: st("minecraft:nether_wart"),
            spawner: st("minecraft:spawner"),
            fence,
            stairs,
            chest,
        }
    }

    /// Applies `StructurePiece` mirror + rotation for `piece_dir` to a fence bitmask `(N<<3)|(E<<2)|(S<<1)|W`.
    fn oriented_fence(&self, piece_dir: Dir, n: bool, e: bool, s: bool, w: bool) -> u32 {
        // SOUTH: identity
        // NORTH: Mirror.LEFT_RIGHT (swaps N <-> S)
        // WEST: Rotation.CLOCKWISE_90 (N->E, E->S, S->W, W->N)
        // EAST: Mirror.LEFT_RIGHT then CW_90 (N->W, E->S, S->E, W->N)
        let (rn, re, rs, rw) = match piece_dir {
            Dir::South => (n, e, s, w),
            Dir::North => (s, e, n, w),
            Dir::West => (w, n, e, s),
            Dir::East => (w, s, e, n),
        };
        let mask = (usize::from(rn) << 3)
            | (usize::from(re) << 2)
            | (usize::from(rs) << 1)
            | usize::from(rw);
        self.fence[mask]
    }

    fn oriented_dir(piece_dir: Dir, local_dir: Dir) -> usize {
        let out = match piece_dir {
            Dir::South => local_dir,
            Dir::North => match local_dir {
                Dir::North => Dir::South,
                Dir::South => Dir::North,
                d => d,
            },
            Dir::West => match local_dir {
                Dir::North => Dir::East,
                Dir::East => Dir::South,
                Dir::South => Dir::West,
                Dir::West => Dir::North,
            },
            Dir::East => match local_dir {
                Dir::North => Dir::West,
                Dir::South => Dir::East,
                Dir::East => Dir::South,
                Dir::West => Dir::North,
            },
        };
        match out {
            Dir::North => 0,
            Dir::East => 1,
            Dir::South => 2,
            Dir::West => 3,
        }
    }
}

struct GridWriter<'a> {
    dim: i32,
    min_cx: i32,
    min_cz: i32,
    min_y: i32,
    max_y: i32,
    grid: &'a mut [Chunk],
}

impl<'a> GridWriter<'a> {
    fn new(center: ChunkPos, min_y: i32, height: i32, grid: &'a mut [Chunk]) -> Self {
        let dim = (grid.len() as f64).sqrt().round() as i32;
        let half = dim / 2;
        Self {
            dim,
            min_cx: center.x - half,
            min_cz: center.z - half,
            min_y,
            max_y: min_y + height - 1,
            grid,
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

    fn place_block(&mut self, p: &Piece, chunk_bb: &BBox, x: i32, y: i32, z: i32, state: u32) {
        let (wx, wy, wz) = p.world_pos(x, y, z);
        if chunk_bb.is_inside(wx, wy, wz) {
            self.set(wx, wy, wz, state);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn gen_box(
        &mut self,
        p: &Piece,
        chunk_bb: &BBox,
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
                    self.place_block(p, chunk_bb, x, y, z, state);
                }
            }
        }
    }

    fn fill_down(
        &mut self,
        p: &Piece,
        chunk_bb: &BBox,
        b: &FortressBlocks,
        x: i32,
        start_y: i32,
        z: i32,
        state: u32,
    ) {
        let (wx, mut wy, wz) = p.world_pos(x, start_y, z);
        if !chunk_bb.is_inside(wx, wy, wz) {
            return;
        }
        while wy > self.min_y + 1 {
            let cur = self.get(wx, wy, wz);
            if cur == b.air || cur == b.lava || cur == b.water {
                self.set(wx, wy, wz, state);
                wy -= 1;
            } else {
                break;
            }
        }
    }
}

fn post_process_piece(w: &mut GridWriter<'_>, p: &mut Piece, chunk_bb: &BBox, b: &FortressBlocks) {
    let nb = b.nether_bricks;
    let air = b.air;
    let ns = b.oriented_fence(p.dir, true, false, true, false);
    let we = b.oriented_fence(p.dir, false, true, false, true);
    let nse = b.oriented_fence(p.dir, true, true, true, false);
    let nsw = b.oriented_fence(p.dir, true, false, true, true);
    let ne = b.oriented_fence(p.dir, true, true, false, false);
    let se = b.oriented_fence(p.dir, false, true, true, false);
    let sw = b.oriented_fence(p.dir, false, false, true, true);
    let nw = b.oriented_fence(p.dir, true, false, false, true);
    let fence_none = b.fence[0];

    match p.kind {
        PieceKind::BridgeCrossing => {
            w.gen_box(p, chunk_bb, 7, 3, 0, 11, 4, 18, nb);
            w.gen_box(p, chunk_bb, 0, 3, 7, 18, 4, 11, nb);
            w.gen_box(p, chunk_bb, 8, 5, 0, 10, 7, 18, air);
            w.gen_box(p, chunk_bb, 0, 5, 8, 18, 7, 10, air);
            w.gen_box(p, chunk_bb, 7, 5, 0, 7, 5, 7, nb);
            w.gen_box(p, chunk_bb, 7, 5, 11, 7, 5, 18, nb);
            w.gen_box(p, chunk_bb, 11, 5, 0, 11, 5, 7, nb);
            w.gen_box(p, chunk_bb, 11, 5, 11, 11, 5, 18, nb);
            w.gen_box(p, chunk_bb, 0, 5, 7, 7, 5, 7, nb);
            w.gen_box(p, chunk_bb, 11, 5, 7, 18, 5, 7, nb);
            w.gen_box(p, chunk_bb, 0, 5, 11, 7, 5, 11, nb);
            w.gen_box(p, chunk_bb, 11, 5, 11, 18, 5, 11, nb);
            w.gen_box(p, chunk_bb, 7, 2, 0, 11, 2, 5, nb);
            w.gen_box(p, chunk_bb, 7, 2, 13, 11, 2, 18, nb);
            w.gen_box(p, chunk_bb, 7, 0, 0, 11, 1, 3, nb);
            w.gen_box(p, chunk_bb, 7, 0, 15, 11, 1, 18, nb);
            for x in 7..=11 {
                for z in 0..=2 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                    w.fill_down(p, chunk_bb, b, x, -1, 18 - z, nb);
                }
            }
            w.gen_box(p, chunk_bb, 0, 2, 7, 5, 2, 11, nb);
            w.gen_box(p, chunk_bb, 13, 2, 7, 18, 2, 11, nb);
            w.gen_box(p, chunk_bb, 0, 0, 7, 3, 1, 11, nb);
            w.gen_box(p, chunk_bb, 15, 0, 7, 18, 1, 11, nb);
            for x in 0..=2 {
                for z in 7..=11 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                    w.fill_down(p, chunk_bb, b, 18 - x, -1, z, nb);
                }
            }
        }
        PieceKind::BridgeEndFiller => {
            let mut srng = WorldgenRandom::new_legacy(i64::from(p.self_seed));
            for x in 0..=4 {
                for y in 3..=4 {
                    let z = srng.next_u32_bounded(8) as i32;
                    w.gen_box(p, chunk_bb, x, y, 0, x, y, z, nb);
                }
            }
            let z0 = srng.next_u32_bounded(8) as i32;
            w.gen_box(p, chunk_bb, 0, 5, 0, 0, 5, z0, nb);
            let z1 = srng.next_u32_bounded(8) as i32;
            w.gen_box(p, chunk_bb, 4, 5, 0, 4, 5, z1, nb);
            for x in 0..=4 {
                let zx = srng.next_u32_bounded(5) as i32;
                w.gen_box(p, chunk_bb, x, 2, 0, x, 2, zx, nb);
            }
            for x in 0..=4 {
                for y in 0..=1 {
                    let zx = srng.next_u32_bounded(3) as i32;
                    w.gen_box(p, chunk_bb, x, y, 0, x, y, zx, nb);
                }
            }
        }
        PieceKind::BridgeStraight => {
            w.gen_box(p, chunk_bb, 0, 3, 0, 4, 4, 18, nb);
            w.gen_box(p, chunk_bb, 1, 5, 0, 3, 7, 18, air);
            w.gen_box(p, chunk_bb, 0, 5, 0, 0, 5, 18, nb);
            w.gen_box(p, chunk_bb, 4, 5, 0, 4, 5, 18, nb);
            w.gen_box(p, chunk_bb, 0, 2, 0, 4, 2, 5, nb);
            w.gen_box(p, chunk_bb, 0, 2, 13, 4, 2, 18, nb);
            w.gen_box(p, chunk_bb, 0, 0, 0, 4, 1, 3, nb);
            w.gen_box(p, chunk_bb, 0, 0, 15, 4, 1, 18, nb);
            for x in 0..=4 {
                for z in 0..=2 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                    w.fill_down(p, chunk_bb, b, x, -1, 18 - z, nb);
                }
            }
            w.gen_box(p, chunk_bb, 0, 1, 1, 0, 4, 1, nse);
            w.gen_box(p, chunk_bb, 0, 3, 4, 0, 4, 4, nse);
            w.gen_box(p, chunk_bb, 0, 3, 14, 0, 4, 14, nse);
            w.gen_box(p, chunk_bb, 0, 1, 17, 0, 4, 17, nse);
            w.gen_box(p, chunk_bb, 4, 1, 1, 4, 4, 1, nsw);
            w.gen_box(p, chunk_bb, 4, 3, 4, 4, 4, 4, nsw);
            w.gen_box(p, chunk_bb, 4, 3, 14, 4, 4, 14, nsw);
            w.gen_box(p, chunk_bb, 4, 1, 17, 4, 4, 17, nsw);
        }
        PieceKind::RoomCrossing => {
            w.gen_box(p, chunk_bb, 0, 0, 0, 6, 1, 6, nb);
            w.gen_box(p, chunk_bb, 0, 2, 0, 6, 7, 6, air);
            w.gen_box(p, chunk_bb, 0, 2, 0, 1, 6, 0, nb);
            w.gen_box(p, chunk_bb, 0, 2, 6, 1, 6, 6, nb);
            w.gen_box(p, chunk_bb, 5, 2, 0, 6, 6, 0, nb);
            w.gen_box(p, chunk_bb, 5, 2, 6, 6, 6, 6, nb);
            w.gen_box(p, chunk_bb, 0, 2, 0, 0, 6, 1, nb);
            w.gen_box(p, chunk_bb, 0, 2, 5, 0, 6, 6, nb);
            w.gen_box(p, chunk_bb, 6, 2, 0, 6, 6, 1, nb);
            w.gen_box(p, chunk_bb, 6, 2, 5, 6, 6, 6, nb);
            w.gen_box(p, chunk_bb, 2, 6, 0, 4, 6, 0, nb);
            w.gen_box(p, chunk_bb, 2, 5, 0, 4, 5, 0, we);
            w.gen_box(p, chunk_bb, 2, 6, 6, 4, 6, 6, nb);
            w.gen_box(p, chunk_bb, 2, 5, 6, 4, 5, 6, we);
            w.gen_box(p, chunk_bb, 0, 6, 2, 0, 6, 4, nb);
            w.gen_box(p, chunk_bb, 0, 5, 2, 0, 5, 4, ns);
            w.gen_box(p, chunk_bb, 6, 6, 2, 6, 6, 4, nb);
            w.gen_box(p, chunk_bb, 6, 5, 2, 6, 5, 4, ns);
            for x in 0..=6 {
                for z in 0..=6 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                }
            }
        }
        PieceKind::StairsRoom => {
            w.gen_box(p, chunk_bb, 0, 0, 0, 6, 1, 6, nb);
            w.gen_box(p, chunk_bb, 0, 2, 0, 6, 10, 6, air);
            w.gen_box(p, chunk_bb, 0, 2, 0, 1, 8, 0, nb);
            w.gen_box(p, chunk_bb, 5, 2, 0, 6, 8, 0, nb);
            w.gen_box(p, chunk_bb, 0, 2, 1, 0, 8, 6, nb);
            w.gen_box(p, chunk_bb, 6, 2, 1, 6, 8, 6, nb);
            w.gen_box(p, chunk_bb, 1, 2, 6, 5, 8, 6, nb);
            w.gen_box(p, chunk_bb, 0, 3, 2, 0, 5, 4, ns);
            w.gen_box(p, chunk_bb, 6, 3, 2, 6, 5, 2, ns);
            w.gen_box(p, chunk_bb, 6, 3, 4, 6, 5, 4, ns);
            w.place_block(p, chunk_bb, 5, 2, 5, nb);
            w.gen_box(p, chunk_bb, 4, 2, 5, 4, 3, 5, nb);
            w.gen_box(p, chunk_bb, 3, 2, 5, 3, 4, 5, nb);
            w.gen_box(p, chunk_bb, 2, 2, 5, 2, 5, 5, nb);
            w.gen_box(p, chunk_bb, 1, 2, 5, 1, 6, 5, nb);
            w.gen_box(p, chunk_bb, 1, 7, 1, 5, 7, 4, nb);
            w.gen_box(p, chunk_bb, 6, 8, 2, 6, 8, 4, air);
            w.gen_box(p, chunk_bb, 2, 6, 0, 4, 8, 0, nb);
            w.gen_box(p, chunk_bb, 2, 5, 0, 4, 5, 0, we);
            for x in 0..=6 {
                for z in 0..=6 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                }
            }
        }
        PieceKind::MonsterThrone => {
            w.gen_box(p, chunk_bb, 0, 2, 0, 6, 7, 7, air);
            w.gen_box(p, chunk_bb, 1, 0, 0, 5, 1, 7, nb);
            w.gen_box(p, chunk_bb, 1, 2, 1, 5, 2, 7, nb);
            w.gen_box(p, chunk_bb, 1, 3, 2, 5, 3, 7, nb);
            w.gen_box(p, chunk_bb, 1, 4, 3, 5, 4, 7, nb);
            w.gen_box(p, chunk_bb, 1, 2, 0, 1, 4, 2, nb);
            w.gen_box(p, chunk_bb, 5, 2, 0, 5, 4, 2, nb);
            w.gen_box(p, chunk_bb, 1, 5, 2, 1, 5, 3, nb);
            w.gen_box(p, chunk_bb, 5, 5, 2, 5, 5, 3, nb);
            w.gen_box(p, chunk_bb, 0, 5, 3, 0, 5, 8, nb);
            w.gen_box(p, chunk_bb, 6, 5, 3, 6, 5, 8, nb);
            w.gen_box(p, chunk_bb, 1, 5, 8, 5, 5, 8, nb);
            let fw = b.oriented_fence(p.dir, false, false, false, true);
            let fe = b.oriented_fence(p.dir, false, true, false, false);
            w.place_block(p, chunk_bb, 1, 6, 3, fw);
            w.place_block(p, chunk_bb, 5, 6, 3, fe);
            w.place_block(p, chunk_bb, 0, 6, 3, ne);
            w.place_block(p, chunk_bb, 6, 6, 3, nw);
            w.gen_box(p, chunk_bb, 0, 6, 4, 0, 6, 7, ns);
            w.gen_box(p, chunk_bb, 6, 6, 4, 6, 6, 7, ns);
            w.place_block(p, chunk_bb, 0, 6, 8, se);
            w.place_block(p, chunk_bb, 6, 6, 8, sw);
            w.gen_box(p, chunk_bb, 1, 6, 8, 5, 6, 8, we);
            w.place_block(p, chunk_bb, 1, 7, 8, fe);
            w.gen_box(p, chunk_bb, 2, 7, 8, 4, 7, 8, we);
            w.place_block(p, chunk_bb, 5, 7, 8, fw);
            w.place_block(p, chunk_bb, 2, 8, 8, fe);
            w.place_block(p, chunk_bb, 3, 8, 8, we);
            w.place_block(p, chunk_bb, 4, 8, 8, fw);
            if !p.placed_spawner {
                let (wx, wy, wz) = p.world_pos(3, 5, 5);
                if chunk_bb.is_inside(wx, wy, wz) {
                    p.placed_spawner = true;
                    w.set(wx, wy, wz, b.spawner);
                }
            }
            for x in 0..=6 {
                for z in 0..=6 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                }
            }
        }
        PieceKind::CastleEntrance => {
            w.gen_box(p, chunk_bb, 0, 3, 0, 12, 4, 12, nb);
            w.gen_box(p, chunk_bb, 0, 5, 0, 12, 13, 12, air);
            w.gen_box(p, chunk_bb, 0, 5, 0, 1, 12, 12, nb);
            w.gen_box(p, chunk_bb, 11, 5, 0, 12, 12, 12, nb);
            w.gen_box(p, chunk_bb, 2, 5, 11, 4, 12, 12, nb);
            w.gen_box(p, chunk_bb, 8, 5, 11, 10, 12, 12, nb);
            w.gen_box(p, chunk_bb, 5, 9, 11, 7, 12, 12, nb);
            w.gen_box(p, chunk_bb, 2, 5, 0, 4, 12, 1, nb);
            w.gen_box(p, chunk_bb, 8, 5, 0, 10, 12, 1, nb);
            w.gen_box(p, chunk_bb, 5, 9, 0, 7, 12, 1, nb);
            w.gen_box(p, chunk_bb, 2, 11, 2, 10, 12, 10, nb);
            w.gen_box(p, chunk_bb, 5, 8, 0, 7, 8, 0, fence_none);
            for i in (1..=11).step_by(2) {
                w.gen_box(p, chunk_bb, i, 10, 0, i, 11, 0, we);
                w.gen_box(p, chunk_bb, i, 10, 12, i, 11, 12, we);
                w.gen_box(p, chunk_bb, 0, 10, i, 0, 11, i, ns);
                w.gen_box(p, chunk_bb, 12, 10, i, 12, 11, i, ns);
                w.place_block(p, chunk_bb, i, 13, 0, nb);
                w.place_block(p, chunk_bb, i, 13, 12, nb);
                w.place_block(p, chunk_bb, 0, 13, i, nb);
                w.place_block(p, chunk_bb, 12, 13, i, nb);
                if i != 11 {
                    w.place_block(p, chunk_bb, i + 1, 13, 0, we);
                    w.place_block(p, chunk_bb, i + 1, 13, 12, we);
                    w.place_block(p, chunk_bb, 0, 13, i + 1, ns);
                    w.place_block(p, chunk_bb, 12, 13, i + 1, ns);
                }
            }
            w.place_block(p, chunk_bb, 0, 13, 0, ne);
            w.place_block(p, chunk_bb, 0, 13, 12, se);
            w.place_block(p, chunk_bb, 12, 13, 12, sw);
            w.place_block(p, chunk_bb, 12, 13, 0, nw);
            for z in (3..=9).step_by(2) {
                w.gen_box(p, chunk_bb, 1, 7, z, 1, 8, z, nsw);
                w.gen_box(p, chunk_bb, 11, 7, z, 11, 8, z, nse);
            }
            w.gen_box(p, chunk_bb, 4, 2, 0, 8, 2, 12, nb);
            w.gen_box(p, chunk_bb, 0, 2, 4, 12, 2, 8, nb);
            w.gen_box(p, chunk_bb, 4, 0, 0, 8, 1, 3, nb);
            w.gen_box(p, chunk_bb, 4, 0, 9, 8, 1, 12, nb);
            w.gen_box(p, chunk_bb, 0, 0, 4, 3, 1, 8, nb);
            w.gen_box(p, chunk_bb, 9, 0, 4, 12, 1, 8, nb);
            for x in 4..=8 {
                for z in 0..=2 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                    w.fill_down(p, chunk_bb, b, x, -1, 12 - z, nb);
                }
            }
            for x in 0..=2 {
                for z in 4..=8 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                    w.fill_down(p, chunk_bb, b, 12 - x, -1, z, nb);
                }
            }
            w.gen_box(p, chunk_bb, 5, 5, 5, 7, 5, 7, nb);
            w.gen_box(p, chunk_bb, 6, 1, 6, 6, 4, 6, air);
            w.place_block(p, chunk_bb, 6, 0, 6, nb);
            w.place_block(p, chunk_bb, 6, 5, 6, b.lava);
        }
        PieceKind::CastleSmallCorridor => {
            w.gen_box(p, chunk_bb, 0, 0, 0, 4, 1, 4, nb);
            w.gen_box(p, chunk_bb, 0, 2, 0, 4, 5, 4, air);
            w.gen_box(p, chunk_bb, 0, 2, 0, 0, 5, 4, nb);
            w.gen_box(p, chunk_bb, 4, 2, 0, 4, 5, 4, nb);
            w.gen_box(p, chunk_bb, 0, 3, 1, 0, 4, 1, ns);
            w.gen_box(p, chunk_bb, 0, 3, 3, 0, 4, 3, ns);
            w.gen_box(p, chunk_bb, 4, 3, 1, 4, 4, 1, ns);
            w.gen_box(p, chunk_bb, 4, 3, 3, 4, 4, 3, ns);
            w.gen_box(p, chunk_bb, 0, 6, 0, 4, 6, 4, nb);
            for x in 0..=4 {
                for z in 0..=4 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                }
            }
        }
        PieceKind::CastleSmallCorridorCrossing => {
            w.gen_box(p, chunk_bb, 0, 0, 0, 4, 1, 4, nb);
            w.gen_box(p, chunk_bb, 0, 2, 0, 4, 5, 4, air);
            w.gen_box(p, chunk_bb, 0, 2, 0, 0, 5, 0, nb);
            w.gen_box(p, chunk_bb, 4, 2, 0, 4, 5, 0, nb);
            w.gen_box(p, chunk_bb, 0, 2, 4, 0, 5, 4, nb);
            w.gen_box(p, chunk_bb, 4, 2, 4, 4, 5, 4, nb);
            w.gen_box(p, chunk_bb, 0, 6, 0, 4, 6, 4, nb);
            for x in 0..=4 {
                for z in 0..=4 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                }
            }
        }
        PieceKind::CastleSmallCorridorLeftTurn => {
            w.gen_box(p, chunk_bb, 0, 0, 0, 4, 1, 4, nb);
            w.gen_box(p, chunk_bb, 0, 2, 0, 4, 5, 4, air);
            w.gen_box(p, chunk_bb, 4, 2, 0, 4, 5, 4, nb);
            w.gen_box(p, chunk_bb, 4, 3, 1, 4, 4, 1, ns);
            w.gen_box(p, chunk_bb, 4, 3, 3, 4, 4, 3, ns);
            w.gen_box(p, chunk_bb, 0, 2, 0, 0, 5, 0, nb);
            w.gen_box(p, chunk_bb, 0, 2, 4, 3, 5, 4, nb);
            w.gen_box(p, chunk_bb, 1, 3, 4, 1, 4, 4, we);
            w.gen_box(p, chunk_bb, 3, 3, 4, 3, 4, 4, we);
            if p.needs_chest {
                let (wx, wy, wz) = p.world_pos(3, 2, 3);
                if chunk_bb.is_inside(wx, wy, wz) {
                    p.needs_chest = false;
                    let cdir = FortressBlocks::oriented_dir(p.dir, Dir::North);
                    w.set(wx, wy, wz, b.chest[cdir]);
                }
            }
            w.gen_box(p, chunk_bb, 0, 6, 0, 4, 6, 4, nb);
            for x in 0..=4 {
                for z in 0..=4 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                }
            }
        }
        PieceKind::CastleSmallCorridorRightTurn => {
            w.gen_box(p, chunk_bb, 0, 0, 0, 4, 1, 4, nb);
            w.gen_box(p, chunk_bb, 0, 2, 0, 4, 5, 4, air);
            w.gen_box(p, chunk_bb, 0, 2, 0, 0, 5, 4, nb);
            w.gen_box(p, chunk_bb, 0, 3, 1, 0, 4, 1, ns);
            w.gen_box(p, chunk_bb, 0, 3, 3, 0, 4, 3, ns);
            w.gen_box(p, chunk_bb, 4, 2, 0, 4, 5, 0, nb);
            w.gen_box(p, chunk_bb, 1, 2, 4, 4, 5, 4, nb);
            w.gen_box(p, chunk_bb, 1, 3, 4, 1, 4, 4, we);
            w.gen_box(p, chunk_bb, 3, 3, 4, 3, 4, 4, we);
            if p.needs_chest {
                let (wx, wy, wz) = p.world_pos(1, 2, 3);
                if chunk_bb.is_inside(wx, wy, wz) {
                    p.needs_chest = false;
                    let cdir = FortressBlocks::oriented_dir(p.dir, Dir::North);
                    w.set(wx, wy, wz, b.chest[cdir]);
                }
            }
            w.gen_box(p, chunk_bb, 0, 6, 0, 4, 6, 4, nb);
            for x in 0..=4 {
                for z in 0..=4 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                }
            }
        }
        PieceKind::CastleCorridorStairs => {
            let s_st = b.stairs[FortressBlocks::oriented_dir(p.dir, Dir::South)];
            for step in 0..=9 {
                let floor = (7 - step).max(1);
                let roof = (floor + 5).max(14 - step).min(13);
                let z = step;
                w.gen_box(p, chunk_bb, 0, 0, z, 4, floor, z, nb);
                w.gen_box(p, chunk_bb, 1, floor + 1, z, 3, roof - 1, z, air);
                if step <= 6 {
                    w.place_block(p, chunk_bb, 1, floor + 1, z, s_st);
                    w.place_block(p, chunk_bb, 2, floor + 1, z, s_st);
                    w.place_block(p, chunk_bb, 3, floor + 1, z, s_st);
                }
                w.gen_box(p, chunk_bb, 0, roof, z, 4, roof, z, nb);
                w.gen_box(p, chunk_bb, 0, floor + 1, z, 0, roof - 1, z, nb);
                w.gen_box(p, chunk_bb, 4, floor + 1, z, 4, roof - 1, z, nb);
                if (step & 1) == 0 {
                    w.gen_box(p, chunk_bb, 0, floor + 2, z, 0, floor + 3, z, ns);
                    w.gen_box(p, chunk_bb, 4, floor + 2, z, 4, floor + 3, z, ns);
                }
                for x in 0..=4 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                }
            }
        }
        PieceKind::CastleCorridorTBalcony => {
            w.gen_box(p, chunk_bb, 0, 0, 0, 8, 1, 8, nb);
            w.gen_box(p, chunk_bb, 0, 2, 0, 8, 5, 8, air);
            w.gen_box(p, chunk_bb, 0, 6, 0, 8, 6, 5, nb);
            w.gen_box(p, chunk_bb, 0, 2, 0, 2, 5, 0, nb);
            w.gen_box(p, chunk_bb, 6, 2, 0, 8, 5, 0, nb);
            w.gen_box(p, chunk_bb, 1, 3, 0, 1, 4, 0, we);
            w.gen_box(p, chunk_bb, 7, 3, 0, 7, 4, 0, we);
            w.gen_box(p, chunk_bb, 0, 2, 4, 8, 2, 8, nb);
            w.gen_box(p, chunk_bb, 1, 1, 4, 2, 2, 4, air);
            w.gen_box(p, chunk_bb, 6, 1, 4, 7, 2, 4, air);
            w.gen_box(p, chunk_bb, 1, 3, 8, 7, 3, 8, we);
            w.place_block(p, chunk_bb, 0, 3, 8, se);
            w.place_block(p, chunk_bb, 8, 3, 8, sw);
            w.gen_box(p, chunk_bb, 0, 3, 6, 0, 3, 7, ns);
            w.gen_box(p, chunk_bb, 8, 3, 6, 8, 3, 7, ns);
            w.gen_box(p, chunk_bb, 0, 3, 4, 0, 5, 5, nb);
            w.gen_box(p, chunk_bb, 8, 3, 4, 8, 5, 5, nb);
            w.gen_box(p, chunk_bb, 1, 3, 5, 2, 5, 5, nb);
            w.gen_box(p, chunk_bb, 6, 3, 5, 7, 5, 5, nb);
            w.gen_box(p, chunk_bb, 1, 4, 5, 1, 5, 5, we);
            w.gen_box(p, chunk_bb, 7, 4, 5, 7, 5, 5, we);
            for z in 0..=5 {
                for x in 0..=8 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                }
            }
        }
        PieceKind::CastleStalkRoom => {
            w.gen_box(p, chunk_bb, 0, 3, 0, 12, 4, 12, nb);
            w.gen_box(p, chunk_bb, 0, 5, 0, 12, 13, 12, air);
            w.gen_box(p, chunk_bb, 0, 5, 0, 1, 12, 12, nb);
            w.gen_box(p, chunk_bb, 11, 5, 0, 12, 12, 12, nb);
            w.gen_box(p, chunk_bb, 2, 5, 11, 4, 12, 12, nb);
            w.gen_box(p, chunk_bb, 8, 5, 11, 10, 12, 12, nb);
            w.gen_box(p, chunk_bb, 5, 9, 11, 7, 12, 12, nb);
            w.gen_box(p, chunk_bb, 2, 5, 0, 4, 12, 1, nb);
            w.gen_box(p, chunk_bb, 8, 5, 0, 10, 12, 1, nb);
            w.gen_box(p, chunk_bb, 5, 9, 0, 7, 12, 1, nb);
            w.gen_box(p, chunk_bb, 2, 11, 2, 10, 12, 10, nb);
            for i in (1..=11).step_by(2) {
                w.gen_box(p, chunk_bb, i, 10, 0, i, 11, 0, we);
                w.gen_box(p, chunk_bb, i, 10, 12, i, 11, 12, we);
                w.gen_box(p, chunk_bb, 0, 10, i, 0, 11, i, ns);
                w.gen_box(p, chunk_bb, 12, 10, i, 12, 11, i, ns);
                w.place_block(p, chunk_bb, i, 13, 0, nb);
                w.place_block(p, chunk_bb, i, 13, 12, nb);
                w.place_block(p, chunk_bb, 0, 13, i, nb);
                w.place_block(p, chunk_bb, 12, 13, i, nb);
                if i != 11 {
                    w.place_block(p, chunk_bb, i + 1, 13, 0, we);
                    w.place_block(p, chunk_bb, i + 1, 13, 12, we);
                    w.place_block(p, chunk_bb, 0, 13, i + 1, ns);
                    w.place_block(p, chunk_bb, 12, 13, i + 1, ns);
                }
            }
            w.place_block(p, chunk_bb, 0, 13, 0, ne);
            w.place_block(p, chunk_bb, 0, 13, 12, se);
            w.place_block(p, chunk_bb, 12, 13, 12, sw);
            w.place_block(p, chunk_bb, 12, 13, 0, nw);
            for z in (3..=9).step_by(2) {
                w.gen_box(p, chunk_bb, 1, 7, z, 1, 8, z, nsw);
                w.gen_box(p, chunk_bb, 11, 7, z, 11, 8, z, nse);
            }
            let n_st = b.stairs[FortressBlocks::oriented_dir(p.dir, Dir::North)];
            let e_st = b.stairs[FortressBlocks::oriented_dir(p.dir, Dir::East)];
            let w_st = b.stairs[FortressBlocks::oriented_dir(p.dir, Dir::West)];
            for i in 0..=6 {
                let z = i + 4;
                for x in 5..=7 {
                    w.place_block(p, chunk_bb, x, 5 + i, z, n_st);
                }
                if (5..=8).contains(&z) {
                    w.gen_box(p, chunk_bb, 5, 5, z, 7, i + 4, z, nb);
                } else if (9..=10).contains(&z) {
                    w.gen_box(p, chunk_bb, 5, 8, z, 7, i + 4, z, nb);
                }
                if i >= 1 {
                    w.gen_box(p, chunk_bb, 5, 6 + i, z, 7, 9 + i, z, air);
                }
            }
            for x in 5..=7 {
                w.place_block(p, chunk_bb, x, 12, 11, n_st);
            }
            w.gen_box(p, chunk_bb, 5, 6, 7, 5, 7, 7, nse);
            w.gen_box(p, chunk_bb, 7, 6, 7, 7, 7, 7, nsw);
            w.gen_box(p, chunk_bb, 5, 13, 12, 7, 13, 12, air);
            w.gen_box(p, chunk_bb, 2, 5, 2, 3, 5, 3, nb);
            w.gen_box(p, chunk_bb, 2, 5, 9, 3, 5, 10, nb);
            w.gen_box(p, chunk_bb, 2, 5, 4, 2, 5, 8, nb);
            w.gen_box(p, chunk_bb, 9, 5, 2, 10, 5, 3, nb);
            w.gen_box(p, chunk_bb, 9, 5, 9, 10, 5, 10, nb);
            w.gen_box(p, chunk_bb, 10, 5, 4, 10, 5, 8, nb);
            w.place_block(p, chunk_bb, 4, 5, 2, w_st);
            w.place_block(p, chunk_bb, 4, 5, 3, w_st);
            w.place_block(p, chunk_bb, 4, 5, 9, w_st);
            w.place_block(p, chunk_bb, 4, 5, 10, w_st);
            w.place_block(p, chunk_bb, 8, 5, 2, e_st);
            w.place_block(p, chunk_bb, 8, 5, 3, e_st);
            w.place_block(p, chunk_bb, 8, 5, 9, e_st);
            w.place_block(p, chunk_bb, 8, 5, 10, e_st);
            w.gen_box(p, chunk_bb, 3, 4, 4, 4, 4, 8, b.soul_sand);
            w.gen_box(p, chunk_bb, 8, 4, 4, 9, 4, 8, b.soul_sand);
            w.gen_box(p, chunk_bb, 3, 5, 4, 4, 5, 8, b.nether_wart);
            w.gen_box(p, chunk_bb, 8, 5, 4, 9, 5, 8, b.nether_wart);
            w.gen_box(p, chunk_bb, 4, 2, 0, 8, 2, 12, nb);
            w.gen_box(p, chunk_bb, 0, 2, 4, 12, 2, 8, nb);
            w.gen_box(p, chunk_bb, 4, 0, 0, 8, 1, 3, nb);
            w.gen_box(p, chunk_bb, 4, 0, 9, 8, 1, 12, nb);
            w.gen_box(p, chunk_bb, 0, 0, 4, 3, 1, 8, nb);
            w.gen_box(p, chunk_bb, 9, 0, 4, 12, 1, 8, nb);
            for x in 4..=8 {
                for z in 0..=2 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                    w.fill_down(p, chunk_bb, b, x, -1, 12 - z, nb);
                }
            }
            for x in 0..=2 {
                for z in 4..=8 {
                    w.fill_down(p, chunk_bb, b, x, -1, z, nb);
                    w.fill_down(p, chunk_bb, b, 12 - x, -1, z, nb);
                }
            }
        }
    }
}

/// Applies all overlapping Paper 26.3 Nether Fortresses (`minecraft:fortress`, step 7)
/// across the 3x3 decorated chunks inside a 5x5 terrain grid centered on `center_pos`.
pub fn apply_nether_fortresses(
    seed: i64,
    center_pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid: &mut [Chunk],
) {
    apply_nether_fortresses_with_radius(seed, center_pos, min_y, height, grid, 1);
}

/// Applies all overlapping Paper 26.3 Nether Fortresses for ONLY the center chunk `pos`
/// inside a 3×3 prototype chunk grid (`grid.len() == 9`).
pub fn apply_nether_fortresses_single_chunk(
    seed: i64,
    pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid_3x3: &mut [Chunk],
) {
    apply_nether_fortresses_with_radius(seed, pos, min_y, height, grid_3x3, 0);
}

fn apply_nether_fortresses_with_radius(
    seed: i64,
    center_pos: ChunkPos,
    min_y: i32,
    height: i32,
    grid: &mut [Chunk],
    decor_radius: i32,
) {
    // nether_complexes structure_set: spacing=27, separation=4, salt=30084232,
    // fortress weight=2, bastion_remnant weight=3 (total=5).
    const SPACING: i32 = 27;
    const RANGE: u32 = 27 - 4;
    const SALT: i32 = 30084232;

    let reg_x = center_pos.x.div_euclid(SPACING);
    let reg_z = center_pos.z.div_euclid(SPACING);
    let mut fortresses: Vec<(ChunkPos, BBox, Vec<Piece>)> = Vec::new();
    let grid_bb = BBox {
        min_x: (center_pos.x - decor_radius) * 16,
        min_y,
        min_z: (center_pos.z - decor_radius) * 16,
        max_x: (center_pos.x + decor_radius) * 16 + 15,
        max_y: min_y + height - 1,
        max_z: (center_pos.z + decor_radius) * 16 + 15,
    };

    for drz in -1..=1 {
        for drx in -1..=1 {
            let rx = reg_x + drx;
            let rz = reg_z + drz;
            let mut rng = WorldgenRandom::new_legacy(0);
            rng.set_large_feature_with_salt(seed, rx, rz, SALT);
            let scx = rx * SPACING + rng.next_u32_bounded(RANGE) as i32;
            let scz = rz * SPACING + rng.next_u32_bounded(RANGE) as i32;
            // Only structures within 8 chunks of our 3x3 decorated region can have references
            if (scx - center_pos.x).abs() > 10 || (scz - center_pos.z).abs() > 10 {
                continue;
            }
            // Select fortress (weight 2) vs bastion_remnant (weight 3)
            let mut sel_rng = WorldgenRandom::new_legacy(0);
            sel_rng.set_large_feature_seed(seed, scx, scz);
            if sel_rng.next_u32_bounded(5) >= 2 {
                continue;
            }
            let (enc, pieces) = FortressBuilder::build(seed, scx, scz);
            if enc.intersects(&grid_bb) {
                fortresses.push((ChunkPos::new(scx, scz), enc, pieces));
            }
        }
    }

    if fortresses.is_empty() {
        return;
    }

    let b = FortressBlocks::get();
    let mut w = GridWriter::new(center_pos, min_y, height, grid);
    for dz in -decor_radius..=decor_radius {
        for dx in -decor_radius..=decor_radius {
            let cx = center_pos.x + dx;
            let cz = center_pos.z + dz;
            let chunk_bb = BBox {
                min_x: cx * 16,
                min_y,
                min_z: cz * 16,
                max_x: cx * 16 + 15,
                max_y: min_y + height - 1,
                max_z: cz * 16 + 15,
            };
            for (_, enc, pieces) in &mut fortresses {
                if !enc.intersects(&chunk_bb) {
                    continue;
                }
                for p in pieces.iter_mut() {
                    if p.bb.intersects(&chunk_bb) {
                        post_process_piece(&mut w, p, &chunk_bb, b);
                    }
                }
            }
        }
    }
    // The natural spawn pass uses structure starts and references to select fortress mobs.
    let center_idx = grid.len() / 2;
    let center = &mut grid[center_idx];
    let bounds = BBox {
        min_x: center_pos.x * 16,
        min_y,
        min_z: center_pos.z * 16,
        max_x: center_pos.x * 16 + 15,
        max_y: min_y + height - 1,
        max_z: center_pos.z * 16 + 15,
    };
    for (anchor, extent, _) in fortresses {
        if !extent.intersects(&bounds) {
            continue;
        }
        if anchor == center_pos {
            center.set_structure_start(
                "minecraft:fortress".to_owned(),
                super::jigsaw::BoundingBox::new(
                    extent.min_x,
                    extent.min_y,
                    extent.min_z,
                    extent.max_x,
                    extent.max_y,
                    extent.max_z,
                ),
            );
        }
        center.add_structure_reference("minecraft:fortress", anchor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_fortress_records_the_start_and_cross_chunk_spawn_references() {
        let seed = 42;
        let mut anchors = (-2..=2).flat_map(|z| (-2..=2).map(move |x| (x, z)));
        let start = anchors
            .find_map(|(x, z)| {
                let mut rng = WorldgenRandom::new_legacy(0);
                rng.set_large_feature_with_salt(seed, x, z, 30084232);
                let pos = ChunkPos::new(
                    x * 27 + rng.next_u32_bounded(23) as i32,
                    z * 27 + rng.next_u32_bounded(23) as i32,
                );
                rng.set_large_feature_seed(seed, pos.x, pos.z);
                (rng.next_u32_bounded(5) < 2).then_some(pos)
            })
            .expect("a fortress candidate in the fixture region");
        let generate = |center: ChunkPos| {
            let mut grid: Vec<_> = (-2..=2)
                .flat_map(|z| {
                    (-2..=2).map(move |x| {
                        Chunk::new_empty(ChunkPos::new(center.x + x, center.z + z), 0, 16)
                    })
                })
                .collect();
            apply_nether_fortresses(seed, center, 0, 256, &mut grid);
            grid.swap_remove(12)
        };
        let chunk = generate(start);
        let bounds = chunk.structure_starts()["minecraft:fortress"];
        let corners = [
            ChunkPos::new(bounds.min_x.div_euclid(16), bounds.min_z.div_euclid(16)),
            ChunkPos::new(bounds.max_x.div_euclid(16), bounds.max_z.div_euclid(16)),
        ];
        let neighbor = corners.into_iter().find(|pos| *pos != start).unwrap();
        let chunk = generate(neighbor);
        assert!(chunk.structure_references()["minecraft:fortress"].contains(&start));
    }
}
