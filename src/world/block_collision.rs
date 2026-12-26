//! Interned collision boxes exported from the pinned Paper block-state registry.

use std::sync::OnceLock;

use serde::Deserialize;

use crate::core::{Aabb, BlockPos, Vec3};

#[derive(Deserialize)]
pub struct BlockCollisionTable {
    shapes: Vec<Vec<[f64; 6]>>,
    state_shape: Vec<usize>,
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
            .any(|b| body.intersects(&Self::world_box(*b, block)))
    }

    pub fn ray_intersects(&self, state: u32, block: BlockPos, from: Vec3, to: Vec3) -> bool {
        self.boxes(state)
            .iter()
            .any(|b| ray_hits_box(from, to, Self::world_box(*b, block)))
    }

    pub(crate) fn world_box(b: [f64; 6], block: BlockPos) -> Aabb {
        Aabb::new(
            f64::from(block.x) + b[0],
            f64::from(block.y) + b[1],
            f64::from(block.z) + b[2],
            f64::from(block.x) + b[3],
            f64::from(block.y) + b[4],
            f64::from(block.z) + b[5],
        )
    }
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
