//! Interned collision boxes exported from the pinned Paper block-state registry.

use std::sync::OnceLock;

use serde::Deserialize;

use super::noise::mth_get_seed;
use crate::core::{Aabb, BlockPos, Direction, Vec3};

#[derive(Deserialize)]
pub struct BlockCollisionTable {
    shapes: Vec<Vec<[f64; 6]>>,
    state_shape: Vec<usize>,
    /// `[mode, max_horizontal, max_vertical]`: mode 0 none, 1 XZ, 2 XYZ.
    offsets: Vec<(u8, f64, f64)>,
    state_offset: Vec<usize>,
}

impl BlockCollisionTable {
    pub fn global() -> &'static Self {
        static TABLE: OnceLock<BlockCollisionTable> = OnceLock::new();
        TABLE.get_or_init(|| {
            serde_json::from_str(include_str!("../../assets/generated/block_collision.json"))
                .expect("valid Paper collision shapes")
        })
    }

    pub fn boxes(&self, state: u32) -> &[[f64; 6]] {
        self.state_shape
            .get(state as usize)
            .and_then(|&index| self.shapes.get(index))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn intersects(&self, state: u32, block: BlockPos, body: &Aabb) -> bool {
        self.boxes(state)
            .iter()
            .any(|b| body.intersects(&self.world_box_at(state, *b, block)))
    }

    /// Paper `BlockStateBase.getOffset(pos)` in world units.
    pub fn offset(&self, state: u32, block: BlockPos) -> [f64; 3] {
        let Some(&index) = self.state_offset.get(state as usize) else {
            return [0.; 3];
        };
        let Some(&(mode, max_horizontal, max_vertical)) = self.offsets.get(index) else {
            return [0.; 3];
        };
        if mode == 0 {
            return [0.; 3];
        }
        let seed = mth_get_seed(block.x, 0, block.z);
        // Paper: ((float)(seed & 15L) / 15.0F - 0.5) * 0.5, clamped to +/-max_h.
        let x = (((seed & 15) as f32 / 15.0_f32) as f64 - 0.5) * 0.5;
        let z = ((((seed >> 8) & 15) as f32 / 15.0_f32) as f64 - 0.5) * 0.5;
        let x = x.clamp(-max_horizontal, max_horizontal);
        let z = z.clamp(-max_horizontal, max_horizontal);
        let y = if mode == 2 {
            ((((seed >> 4) & 15) as f32 / 15.0_f32) as f64 - 1.0) * max_vertical
        } else {
            0.0
        };
        [x, y, z]
    }

    pub fn world_box_at(&self, state: u32, b: [f64; 6], block: BlockPos) -> Aabb {
        let [ox, oy, oz] = self.offset(state, block);
        Aabb::new(
            f64::from(block.x) + b[0] + ox,
            f64::from(block.y) + b[1] + oy,
            f64::from(block.z) + b[2] + oz,
            f64::from(block.x) + b[3] + ox,
            f64::from(block.y) + b[4] + oy,
            f64::from(block.z) + b[5] + oz,
        )
    }

    /// Whether the block collision shape covers the complete face in `direction`.
    pub fn has_full_face(&self, state: u32, direction: Direction) -> bool {
        let mut rects = Vec::new();
        self.collect_face_rects(state, direction, &mut rects);
        rect_union_covers_unit_square(&rects)
    }

    /// Port of Paper `Shapes.mergedFaceOccludes` for two block collision shapes:
    /// do the faces touching the shared boundary cover the whole unit square?
    pub fn merged_face_occludes(
        &self,
        from_state: u32,
        to_state: u32,
        direction: Direction,
    ) -> bool {
        let mut rects = Vec::new();
        self.collect_face_rects(from_state, direction, &mut rects);
        self.collect_face_rects(to_state, direction.opposite(), &mut rects);
        rect_union_covers_unit_square(&rects)
    }

    fn collect_face_rects(&self, state: u32, direction: Direction, out: &mut Vec<[f64; 6]>) {
        let (axis, positive) = match direction {
            Direction::East => (0, true),
            Direction::West => (0, false),
            Direction::Up => (1, true),
            Direction::Down => (1, false),
            Direction::South => (2, true),
            Direction::North => (2, false),
        };
        let boundary = if positive { 1. } else { 0. };
        for b in self.boxes(state) {
            let (near, far) = if positive {
                (b[axis + 3], b[axis])
            } else {
                (b[axis], b[axis + 3])
            };
            if near == far || (near - boundary).abs() > 1e-7 {
                continue;
            }
            let (u_axis, v_axis) = match axis {
                0 => (1, 2),
                1 => (0, 2),
                _ => (0, 1),
            };
            // Flatten the slice onto the boundary plane: [u0, v0, u1, v1].
            out.push([b[u_axis], b[v_axis], b[u_axis + 3], b[v_axis + 3], 0., 0.]);
        }
    }

    pub(crate) fn clear_ray(
        &self,
        from: Vec3,
        to: Vec3,
        mut state_at: impl FnMut(BlockPos) -> u32,
    ) -> bool {
        // Walk voxel boundaries in increasing segment parameter, including the
        // origin and destination voxels. Test the actual collider in each voxel.
        let mut block = from.block_pos();
        let end = to.block_pos();
        let axis = |start: f64, finish: f64| {
            let d = finish - start;
            if d == 0. {
                return (0, f64::INFINITY, f64::INFINITY);
            }
            let step = if d > 0. { 1 } else { -1 };
            let edge = start.floor() + if step > 0 { 1. } else { 0. };
            (step, (edge - start) / d, 1. / d.abs())
        };
        let (sx, mut x, dx) = axis(from.x, to.x);
        let (sy, mut y, dy) = axis(from.y, to.y);
        let (sz, mut z, dz) = axis(from.z, to.z);
        loop {
            let state = state_at(block);
            if state != 0 && self.ray_intersects(state, block, from, to) {
                return false;
            }
            if block == end {
                return true;
            }
            if block.x == end.x {
                x = f64::INFINITY;
            }
            if block.y == end.y {
                y = f64::INFINITY;
            }
            if block.z == end.z {
                z = f64::INFINITY;
            }
            if x < y && x < z {
                block.x += sx;
                x += dx;
            } else if y < z {
                block.y += sy;
                y += dy;
            } else {
                block.z += sz;
                z += dz;
            }
        }
    }

    pub fn ray_intersects(&self, state: u32, block: BlockPos, from: Vec3, to: Vec3) -> bool {
        self.boxes(state)
            .iter()
            .any(|b| ray_hits_box(from, to, self.world_box_at(state, *b, block)))
    }
}

fn rect_union_covers_unit_square(rects: &[[f64; 6]]) -> bool {
    if rects.is_empty() {
        return false;
    }
    let mut xs: Vec<f64> = vec![0., 1.];
    let mut ys: Vec<f64> = vec![0., 1.];
    for r in rects {
        for v in [r[0], r[2]] {
            if v > 0. && v < 1. {
                xs.push(v);
            }
        }
        for v in [r[1], r[3]] {
            if v > 0. && v < 1. {
                ys.push(v);
            }
        }
    }
    xs.sort_by(f64::total_cmp);
    ys.sort_by(f64::total_cmp);
    xs.dedup();
    ys.dedup();
    for wx in xs.windows(2) {
        let cx = (wx[0] + wx[1]) / 2.;
        for wy in ys.windows(2) {
            let cy = (wy[0] + wy[1]) / 2.;
            if !rects
                .iter()
                .any(|r| cx > r[0] && cx < r[2] && cy > r[1] && cy < r[3])
            {
                return false;
            }
        }
    }
    true
}

fn ray_hits_box(from: Vec3, to: Vec3, bounds: Aabb) -> bool {
    let mut enter: f64 = 0.0;
    let mut exit: f64 = 1.0;
    for (origin, delta, min, max) in [
        (from.x, to.x - from.x, bounds.min_x, bounds.max_x),
        (from.y, to.y - from.y, bounds.min_y, bounds.max_y),
        (from.z, to.z - from.z, bounds.min_z, bounds.max_z),
    ] {
        if delta.abs() < f64::EPSILON {
            if origin < min || origin > max {
                return false;
            }
        } else {
            let a = (min - origin) / delta;
            let b = (max - origin) / delta;
            enter = enter.max(a.min(b));
            exit = exit.min(a.max(b));
            if enter > exit {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::GameRegistries;

    #[test]
    fn paper_shapes_cover_every_state() {
        let table = BlockCollisionTable::global();
        assert_eq!(table.state_shape.len(), 35_723);
        assert!(table.boxes(0).is_empty());
        assert!(table.boxes(u32::MAX).is_empty());
    }

    #[test]
    fn slab_and_fence_use_their_actual_boxes() {
        let table = BlockCollisionTable::global();
        let regs = GameRegistries::global();
        let slab = regs.block_state_id("minecraft:stone_slab").unwrap();
        let fence = regs.block_state_id("minecraft:oak_fence").unwrap();
        let origin = BlockPos::ZERO;
        assert!(table.intersects(slab, origin, &Aabb::new(0.4, 0.1, 0.4, 0.6, 0.4, 0.6)));
        assert!(!table.intersects(slab, origin, &Aabb::new(0.4, 0.6, 0.4, 0.6, 0.9, 0.6)));
        assert!(table.intersects(fence, origin, &Aabb::new(0.4, 0.5, 0.4, 0.6, 1.4, 0.6)));
        assert!(!table.intersects(fence, origin, &Aabb::new(0.8, 0.5, 0.8, 0.9, 1.4, 0.9)));
    }

    #[test]
    fn fluid_face_occlusion_matches_full_blocks_only() {
        let table = BlockCollisionTable::global();
        let regs = GameRegistries::global();
        let stone = regs.block_state_id("minecraft:stone").unwrap();
        let leaves = regs.block_state_id("minecraft:oak_leaves").unwrap();
        let slab = regs.block_state_id("minecraft:stone_slab").unwrap();
        let trapdoor = crate::core::BlockStateTable::global()
            .state_id(
                "minecraft:oak_trapdoor",
                &[
                    ("facing".into(), "north".into()),
                    ("open".into(), "true".into()),
                    ("waterlogged".into(), "false".into()),
                ],
            )
            .unwrap();
        assert!(table.merged_face_occludes(0, stone, Direction::East));
        assert!(table.merged_face_occludes(0, leaves, Direction::East));
        assert!(table.has_full_face(leaves, Direction::Down));
        assert!(!table.merged_face_occludes(0, slab, Direction::East));
        assert!(!table.merged_face_occludes(0, trapdoor, Direction::East));
    }

    #[test]
    fn pointed_dripstone_collision_offset_matches_paper_per_position() {
        use crate::world::noise::mth_get_seed;
        let table = BlockCollisionTable::global();
        let regs = GameRegistries::global();
        let tip_up = regs.block_state_id("minecraft:pointed_dripstone").unwrap();
        // Paper SHAPE_TIP_UP = Block.column(6, 0, 11), unoffset base [-0.1875].. etc.
        let base = table.boxes(tip_up);
        assert_eq!(base.len(), 1);
        assert!((base[0][0] - 0.3125).abs() < 1e-9);
        assert!((base[0][3] - 0.6875).abs() < 1e-9);
        assert!((base[0][4] - 0.6875).abs() < 1e-9);

        let origin = table.offset(tip_up, BlockPos::ZERO);
        assert!((origin[0] + 0.125).abs() < 1e-9);
        assert!((origin[1]).abs() < 1e-9);
        assert!((origin[2] + 0.125).abs() < 1e-9);

        let pos = BlockPos::new(7, 0, -3);
        let seed = mth_get_seed(7, 0, -3);
        let expected_x =
            ((((seed & 15) as f32 / 15.0_f32) as f64 - 0.5) * 0.5).clamp(-0.125, 0.125);
        let expected_z =
            (((((seed >> 8) & 15) as f32 / 15.0_f32) as f64 - 0.5) * 0.5).clamp(-0.125, 0.125);
        let offset = table.offset(tip_up, pos);
        assert!((offset[0] - expected_x).abs() < 1e-12);
        assert!((offset[1]).abs() < 1e-12);
        assert!((offset[2] - expected_z).abs() < 1e-12);

        let origin_box = table.world_box_at(tip_up, base[0], BlockPos::ZERO);
        let pos_box = table.world_box_at(tip_up, base[0], pos);
        assert!((origin_box.min_x - 0.1875).abs() < 1e-9);
        assert!((pos_box.min_x - (f64::from(pos.x) + base[0][0] + expected_x)).abs() < 1e-9);
        assert!((origin_box.min_x - pos_box.min_x).abs() > 1e-6);

        // XZ mode has no vertical offset even though getOffset at origin gives x/z only.
        let max_h = 0.125;
        assert!(offset[0] >= -max_h && offset[0] <= max_h);
    }

    #[test]
    fn ray_passes_above_a_slab_but_hits_a_full_block() {
        let table = BlockCollisionTable::global();
        let regs = GameRegistries::global();
        let slab = regs.block_state_id("minecraft:stone_slab").unwrap();
        let stone = regs.block_state_id("minecraft:stone").unwrap();
        let from = Vec3::new(-1.0, 0.75, 0.5);
        let to = Vec3::new(2.0, 0.75, 0.5);
        assert!(!table.ray_intersects(slab, BlockPos::ZERO, from, to));
        assert!(table.ray_intersects(stone, BlockPos::ZERO, from, to));
    }
}
