//! Generic axis-aligned bounding box (AABB) collision, voxel swept movement
//! with vanilla-aligned step-up, fluid immersion/flow queries, and 3D voxel DDA
//! raycasting.
//!
//! Designed as the shared physics kernel for item drops, future mobs,
//! projectiles, and player collision/raycast queries, mirroring vanilla
//! Minecraft 26.3 (`AABB`, `Entity.collide`, `Direction.axisStepOrder`,
//! `FluidState`, and `BlockGetter.clip`).
use super::{
    BlockPos,
    physics::{FluidKind, fluid_info},
};
use crate::game::registry;

/// Epsilon used by vanilla `AABB` / `Shapes.collide` to avoid floating-point
/// tunneling and spurious face contacts.
pub const COLLISION_EPSILON: f64 = 1.0e-7;

/// World-space Axis-Aligned Bounding Box (`min[i] <= max[i]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

impl Aabb {
    /// Create a normalized AABB ensuring `min[i] <= max[i]` on every axis.
    pub fn new(a: [f64; 3], b: [f64; 3]) -> Self {
        Self {
            min: [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2])],
            max: [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])],
        }
    }

    /// Construct an entity AABB centered horizontally on `feet` (`x, z`) with
    /// bottom at `feet[1]` and top at `feet[1] + height`.
    pub fn from_feet(feet: [f64; 3], half_width: f64, height: f64) -> Self {
        Self {
            min: [feet[0] - half_width, feet[1], feet[2] - half_width],
            max: [feet[0] + half_width, feet[1] + height, feet[2] + half_width],
        }
    }

    /// Full 1×1×1 unit block cube at `pos`.
    pub fn unit_block(pos: BlockPos) -> Self {
        let [x, y, z] = pos.0.map(f64::from);
        Self {
            min: [x, y, z],
            max: [x + 1.0, y + 1.0, z + 1.0],
        }
    }

    /// Sub-block box positioned relative to `pos` (local coordinates in `0.0..=1.5`).
    pub fn from_block_local(pos: BlockPos, local_min: [f64; 3], local_max: [f64; 3]) -> Self {
        let [x, y, z] = pos.0.map(f64::from);
        Self {
            min: [x + local_min[0], y + local_min[1], z + local_min[2]],
            max: [x + local_max[0], y + local_max[1], z + local_max[2]],
        }
    }

    pub fn translate(self, delta: [f64; 3]) -> Self {
        Self {
            min: [
                self.min[0] + delta[0],
                self.min[1] + delta[1],
                self.min[2] + delta[2],
            ],
            max: [
                self.max[0] + delta[0],
                self.max[1] + delta[1],
                self.max[2] + delta[2],
            ],
        }
    }

    /// Expand this box along the direction of `delta` (vanilla `AABB.expandTowards`).
    pub fn expand_towards(self, delta: [f64; 3]) -> Self {
        let mut min = self.min;
        let mut max = self.max;
        for i in 0..3 {
            if delta[i] < 0.0 {
                min[i] += delta[i];
            } else if delta[i] > 0.0 {
                max[i] += delta[i];
            }
        }
        Self { min, max }
    }

    pub fn inflate(self, dx: f64, dy: f64, dz: f64) -> Self {
        Self::new(
            [self.min[0] - dx, self.min[1] - dy, self.min[2] - dz],
            [self.max[0] + dx, self.max[1] + dy, self.max[2] + dz],
        )
    }

    pub fn deflate(self, amount: f64) -> Self {
        self.inflate(-amount, -amount, -amount)
    }

    /// Strict open-interval intersection (matches vanilla `AABB.intersects`).
    pub fn intersects(self, other: Self) -> bool {
        self.min[0] < other.max[0]
            && self.max[0] > other.min[0]
            && self.min[1] < other.max[1]
            && self.max[1] > other.min[1]
            && self.min[2] < other.max[2]
            && self.max[2] > other.min[2]
    }

    pub fn contains_point(self, p: [f64; 3]) -> bool {
        p[0] >= self.min[0]
            && p[0] < self.max[0]
            && p[1] >= self.min[1]
            && p[1] < self.max[1]
            && p[2] >= self.min[2]
            && p[2] < self.max[2]
    }

    pub fn center(self) -> [f64; 3] {
        [
            0.5 * (self.min[0] + self.max[0]),
            0.5 * (self.min[1] + self.max[1]),
            0.5 * (self.min[2] + self.max[2]),
        ]
    }

    pub fn size(self) -> [f64; 3] {
        [
            self.max[0] - self.min[0],
            self.max[1] - self.min[1],
            self.max[2] - self.min[2],
        ]
    }

    /// Clip a single-axis translation `delta` of `self` against `obstacle`
    /// (matches vanilla `Shapes.collide` / `AABB` swept axis resolution).
    pub fn clip_axis(self, axis: usize, obstacle: Self, delta: f64) -> f64 {
        if delta == 0.0 {
            return 0.0;
        }
        let (a1, a2) = match axis {
            0 => (1, 2),
            1 => (0, 2),
            _ => (0, 1),
        };
        if self.max[a1] <= obstacle.min[a1] + COLLISION_EPSILON
            || self.min[a1] >= obstacle.max[a1] - COLLISION_EPSILON
            || self.max[a2] <= obstacle.min[a2] + COLLISION_EPSILON
            || self.min[a2] >= obstacle.max[a2] - COLLISION_EPSILON
        {
            return delta;
        }
        if delta > 0.0 && self.max[axis] <= obstacle.min[axis] + COLLISION_EPSILON {
            let gap = obstacle.min[axis] - self.max[axis];
            if gap < delta {
                return gap.max(0.0);
            }
        } else if delta < 0.0 && self.min[axis] >= obstacle.max[axis] - COLLISION_EPSILON {
            let gap = obstacle.max[axis] - self.min[axis];
            if gap > delta {
                return gap.min(0.0);
            }
        }
        delta
    }

    /// Ray-AABB slab intersection for `origin + t * dir` with `0 <= t <= max_dist`.
    /// Returns `(t, outward_face_normal)` on hit.
    pub fn ray_intersect(
        self,
        origin: [f64; 3],
        dir: [f64; 3],
        max_dist: f64,
    ) -> Option<(f64, [i32; 3])> {
        let mut t_min = 0.0f64;
        let mut t_max = max_dist;
        let mut hit_normal: Option<[i32; 3]> = None;

        for axis in 0..3 {
            if dir[axis].abs() < 1e-12 {
                if origin[axis] < self.min[axis] || origin[axis] > self.max[axis] {
                    return None;
                }
                continue;
            }
            let inv = 1.0 / dir[axis];
            let mut t1 = (self.min[axis] - origin[axis]) * inv;
            let mut t2 = (self.max[axis] - origin[axis]) * inv;
            let mut normal = [0, 0, 0];
            normal[axis] = -1;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
                normal[axis] = 1;
            }
            if t1 > t_min {
                t_min = t1;
                hit_normal = Some(normal);
            }
            t_max = t_max.min(t2);
            if t_min > t_max {
                return None;
            }
        }
        Some((t_min, hit_normal.unwrap_or_else(|| dominant_opposite_normal(dir))))
    }
}

fn dominant_opposite_normal(dir: [f64; 3]) -> [i32; 3] {
    let ax = dir[0].abs();
    let ay = dir[1].abs();
    let az = dir[2].abs();
    if ay >= ax && ay >= az {
        [0, if dir[1] > 0.0 { -1 } else { 1 }, 0]
    } else if ax >= az {
        [if dir[0] > 0.0 { -1 } else { 1 }, 0, 0]
    } else {
        [0, 0, if dir[2] > 0.0 { -1 } else { 1 }]
    }
}

/// Result of sweeping an entity AABB through voxel terrain with optional step-up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SweepResult {
    /// Actual collision-resolved translation applied to the AABB.
    pub delta: [f64; 3],
    pub collided_x: bool,
    pub collided_y: bool,
    pub collided_z: bool,
    /// True if downward Y motion was blocked or the entity stepped up onto support.
    pub on_ground: bool,
    /// True if horizontal obstruction was cleared via step-up.
    pub stepped_up: bool,
}

/// Fluid immersion and flow state sampled across an entity's AABB
/// (mirrors vanilla 26.3 `EntityFluidInteraction`).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct FluidState {
    pub in_water: bool,
    pub in_lava: bool,
    /// Maximum vertical water immersion depth above `aabb.min[1]`.
    pub water_height: f64,
    /// Maximum vertical lava immersion depth above `aabb.min[1]`.
    pub lava_height: f64,
    /// Raw accumulated per-cell water flow (scaled by shallow depth `< 0.4`).
    water_flow: [f64; 3],
    water_samples: u32,
    /// Raw accumulated per-cell lava flow (scaled by shallow depth `< 0.4`).
    lava_flow: [f64; 3],
    lava_samples: u32,
    /// Default non-player per-tick fluid current acceleration vector from rest.
    pub flow: [f64; 3],
}

impl FluidState {
    /// Vanilla 26.3 `EntityFluidInteraction.CurrentAccumulator.applyTo`
    /// (`WATER_FLOW_SCALE = 0.014`, Overworld `LAVA_SLOW_FLOW_SCALE = 0.0023333...`).
    ///
    /// Non-player entities normalize the accumulated current; players average
    /// across touched cells. Near-stationary entities (`|vx| < 0.003 && |vz| < 0.003`)
    /// receive vanilla's `0.0045` minimum push threshold so tiny currents still
    /// initiate movement.
    pub fn current_impulse(&self, current_vel: [f64; 3], is_player: bool) -> [f64; 3] {
        const WATER_SCALE: f64 = 0.014;
        const LAVA_SCALE: f64 = 0.002_333_333_333_333_333_5;
        const MIN_PUSH: f64 = 0.004_500_000_000_000_000_5;

        let mut total = [0.0; 3];
        let mut add = |accum: [f64; 3], samples: u32, scale: f64| {
            if samples == 0 {
                return;
            }
            let len_sq = accum[0] * accum[0] + accum[1] * accum[1] + accum[2] * accum[2];
            if len_sq < 1.0e-5 {
                return;
            }
            let mut impulse = if is_player {
                let inv = scale / f64::from(samples);
                [accum[0] * inv, accum[1] * inv, accum[2] * inv]
            } else {
                let inv = scale / len_sq.sqrt();
                [accum[0] * inv, accum[1] * inv, accum[2] * inv]
            };
            let imp_len =
                (impulse[0] * impulse[0] + impulse[1] * impulse[1] + impulse[2] * impulse[2])
                    .sqrt();
            if current_vel[0].abs() < 0.003
                && current_vel[2].abs() < 0.003
                && imp_len > 1e-12
                && imp_len < MIN_PUSH
            {
                let boost = MIN_PUSH / imp_len;
                impulse[0] *= boost;
                impulse[1] *= boost;
                impulse[2] *= boost;
            }
            total[0] += impulse[0];
            total[1] += impulse[1];
            total[2] += impulse[2];
        };
        add(self.water_flow, self.water_samples, WATER_SCALE);
        add(self.lava_flow, self.lava_samples, LAVA_SCALE);
        total
    }
}

/// Fluid hit filtering mode for voxel raycasts (`ClipContext.Fluid`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FluidClip {
    /// Ignore fluids; stop on non-air, non-liquid blocks.
    None,
    /// Stop on fluid source blocks (`level == 0`), waterlogged blocks, or colliding blocks.
    SourceOnly,
    /// Stop on any fluid block or any non-air block.
    Any,
}

/// Hit result from [`raycast_blocks`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RaycastHit {
    pub pos: BlockPos,
    pub normal: [i32; 3],
    pub point: [f64; 3],
    pub distance: f64,
}

/// Convert Minecraft entity `(yaw, pitch)` in degrees into a unit look vector.
pub fn look_direction(yaw: f32, pitch: f32) -> [f64; 3] {
    let yaw_rad = f64::from(yaw).to_radians();
    let pitch_rad = f64::from(pitch).to_radians();
    let cos_pitch = pitch_rad.cos();
    [
        -yaw_rad.sin() * cos_pitch,
        -pitch_rad.sin(),
        yaw_rad.cos() * cos_pitch,
    ]
}

/// Resolve the approximate vanilla collision AABB for a block state at `pos`.
///
/// Returns `None` for non-colliding blocks (air, flowers, fluids, open fence
/// gates, 1-layer snow, etc.) and property-accurate bounding boxes for common
/// partial blocks (slabs, snow layers, carpets, beds, chests, fences, walls,
/// trapdoors, farmland, soul sand).
pub fn block_collision_box(pos: BlockPos, state: i32) -> Option<Aabb> {
    let (_, bdef, sdef) = registry().state_by_id(state)?;
    if !sdef.collision {
        return None;
    }
    let path = bdef.name.strip_prefix("minecraft:").unwrap_or(&bdef.name);
    if path.ends_with("_slab") {
        return match sdef.properties.get("type").map(String::as_str) {
            Some("bottom") => Some(Aabb::from_block_local(pos, [0.0, 0.0, 0.0], [1.0, 0.5, 1.0])),
            Some("top") => Some(Aabb::from_block_local(pos, [0.0, 0.5, 0.0], [1.0, 1.0, 1.0])),
            _ => Some(Aabb::unit_block(pos)),
        };
    }
    if path.ends_with("_fence_gate") {
        if sdef.properties.get("open").map(String::as_str) == Some("true") {
            return None;
        }
        return Some(Aabb::from_block_local(
            pos,
            [0.0, 0.0, 0.0],
            [1.0, 1.5, 1.0],
        ));
    }
    if path.ends_with("_fence") || path.ends_with("_wall") {
        return Some(Aabb::from_block_local(
            pos,
            [0.0, 0.0, 0.0],
            [1.0, 1.5, 1.0],
        ));
    }
    if path.ends_with("_carpet") {
        return Some(Aabb::from_block_local(
            pos,
            [0.0, 0.0, 0.0],
            [1.0, 0.0625, 1.0],
        ));
    }
    if path == "snow" {
        let layers = sdef
            .properties
            .get("layers")
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(1);
        if layers <= 1 {
            return None;
        }
        let h = f64::from(layers - 1) * 0.125;
        return Some(Aabb::from_block_local(pos, [0.0, 0.0, 0.0], [1.0, h, 1.0]));
    }
    if matches!(path, "farmland" | "dirt_path") {
        return Some(Aabb::from_block_local(
            pos,
            [0.0, 0.0, 0.0],
            [1.0, 0.9375, 1.0],
        ));
    }
    if path == "soul_sand" {
        return Some(Aabb::from_block_local(
            pos,
            [0.0, 0.0, 0.0],
            [1.0, 0.875, 1.0],
        ));
    }
    if path.ends_with("_bed") {
        return Some(Aabb::from_block_local(
            pos,
            [0.0, 0.0, 0.0],
            [1.0, 0.5625, 1.0],
        ));
    }
    if matches!(path, "chest" | "trapped_chest" | "ender_chest") {
        return Some(Aabb::from_block_local(
            pos,
            [0.0625, 0.0, 0.0625],
            [0.9375, 0.875, 0.9375],
        ));
    }
    if path.ends_with("_trapdoor") {
        if sdef.properties.get("open").map(String::as_str) == Some("true") {
            let (min, max) = match sdef.properties.get("facing").map(String::as_str) {
                Some("north") => ([0.0, 0.0, 0.8125], [1.0, 1.0, 1.0]),
                Some("south") => ([0.0, 0.0, 0.0], [1.0, 1.0, 0.1875]),
                Some("west") => ([0.8125, 0.0, 0.0], [1.0, 1.0, 1.0]),
                Some("east") => ([0.0, 0.0, 0.0], [0.1875, 1.0, 1.0]),
                _ => ([0.0, 0.0, 0.0], [1.0, 0.1875, 1.0]),
            };
            return Some(Aabb::from_block_local(pos, min, max));
        }
        return match sdef.properties.get("half").map(String::as_str) {
            Some("top") => Some(Aabb::from_block_local(
                pos,
                [0.0, 0.8125, 0.0],
                [1.0, 1.0, 1.0],
            )),
            _ => Some(Aabb::from_block_local(
                pos,
                [0.0, 0.0, 0.0],
                [1.0, 0.1875, 1.0],
            )),
        };
    }
    Some(Aabb::unit_block(pos))
}

/// Vanilla 26.3 `Direction.axisStepOrder(movement)`: always resolve Y first,
/// then the horizontal axis with larger absolute displacement.
fn axis_step_order(delta: [f64; 3]) -> [usize; 3] {
    if delta[2].abs() > delta[0].abs() {
        [1, 2, 0]
    } else {
        [1, 0, 2]
    }
}

fn collect_block_colliders(
    region: Aabb,
    block_at: &impl Fn(BlockPos) -> Option<i32>,
    out: &mut Vec<Aabb>,
) {
    let min_x = (region.min[0] - COLLISION_EPSILON).floor() as i32;
    let max_x = (region.max[0] + COLLISION_EPSILON).floor() as i32;
    // Include one block below `min.y` so 1.5-tall blocks (fences/walls) are caught.
    let min_y = (region.min[1] - COLLISION_EPSILON).floor() as i32 - 1;
    let max_y = (region.max[1] + COLLISION_EPSILON).floor() as i32;
    let min_z = (region.min[2] - COLLISION_EPSILON).floor() as i32;
    let max_z = (region.max[2] + COLLISION_EPSILON).floor() as i32;

    for y in min_y..=max_y {
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                let pos = BlockPos([x, y, z]);
                if !pos.valid() {
                    continue;
                }
                let maybe_box = match block_at(pos) {
                    Some(state) => block_collision_box(pos, state),
                    // Treat unloaded chunks conservatively as solid barriers so
                    // entities never fall through or clip out of loaded space.
                    None => Some(Aabb::unit_block(pos)),
                };
                if let Some(b) = maybe_box
                    && b.intersects(region)
                {
                    out.push(b);
                }
            }
        }
    }
}

fn collide_with_boxes(aabb: Aabb, delta: [f64; 3], boxes: &[Aabb]) -> [f64; 3] {
    if boxes.is_empty() {
        return delta;
    }
    let mut resolved = [0.0; 3];
    for axis in axis_step_order(delta) {
        let mut step = delta[axis];
        if step == 0.0 {
            continue;
        }
        let moved = aabb.translate(resolved);
        for &obstacle in boxes {
            step = moved.clip_axis(axis, obstacle, step);
            if step == 0.0 {
                break;
            }
        }
        resolved[axis] = step;
    }
    resolved
}

/// True if `aabb` overlaps any solid block collision box in loaded space.
pub fn has_block_collision(aabb: Aabb, block_at: impl Fn(BlockPos) -> Option<i32>) -> bool {
    let min_x = (aabb.min[0] - COLLISION_EPSILON).floor() as i32;
    let max_x = (aabb.max[0] + COLLISION_EPSILON).floor() as i32;
    let min_y = (aabb.min[1] - COLLISION_EPSILON).floor() as i32 - 1;
    let max_y = (aabb.max[1] + COLLISION_EPSILON).floor() as i32;
    let min_z = (aabb.min[2] - COLLISION_EPSILON).floor() as i32;
    let max_z = (aabb.max[2] + COLLISION_EPSILON).floor() as i32;

    for y in min_y..=max_y {
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                let pos = BlockPos([x, y, z]);
                if !pos.valid() {
                    continue;
                }
                let maybe_box = match block_at(pos) {
                    Some(state) => block_collision_box(pos, state),
                    None => Some(Aabb::unit_block(pos)),
                };
                if let Some(b) = maybe_box
                    && b.intersects(aabb)
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Sweep `aabb` by `delta` against voxel blocks, applying vanilla 26.3 step-up
/// (`Entity.collide`) when grounded or colliding downwards with `step_height > 0`.
pub fn sweep_aabb(
    aabb: Aabb,
    delta: [f64; 3],
    step_height: f64,
    was_on_ground: bool,
    block_at: impl Fn(BlockPos) -> Option<i32>,
) -> SweepResult {
    if delta == [0.0, 0.0, 0.0] {
        return SweepResult {
            delta,
            collided_x: false,
            collided_y: false,
            collided_z: false,
            on_ground: was_on_ground,
            stepped_up: false,
        };
    }

    let swept_region = aabb.expand_towards(delta);
    let mut colliders = Vec::with_capacity(16);
    collect_block_colliders(swept_region, &block_at, &mut colliders);
    let collided = collide_with_boxes(aabb, delta, &colliders);

    let collided_x = (collided[0] - delta[0]).abs() > COLLISION_EPSILON;
    let collided_y = (collided[1] - delta[1]).abs() > COLLISION_EPSILON;
    let collided_z = (collided[2] - delta[2]).abs() > COLLISION_EPSILON;
    let collided_down = collided_y && delta[1] < 0.0;

    if (collided_down || was_on_ground) && (collided_x || collided_z) && step_height > 0.0 {
        let base_box = if collided_down {
            aabb.translate([0.0, collided[1], 0.0])
        } else {
            aabb
        };
        let mut step_region = base_box.expand_towards([delta[0], step_height, delta[2]]);
        if !collided_down {
            step_region = step_region.expand_towards([0.0, -1.0e-5, 0.0]);
        }
        let mut step_boxes = Vec::with_capacity(24);
        collect_block_colliders(step_region, &block_at, &mut step_boxes);

        let mut candidates: Vec<f64> = Vec::with_capacity(8);
        for b in &step_boxes {
            let rel = b.max[1] - base_box.min[1];
            if rel > COLLISION_EPSILON && rel <= step_height + COLLISION_EPSILON {
                candidates.push(rel);
            }
        }
        candidates.sort_by(f64::total_cmp);
        candidates.dedup_by(|a, b| (*a - *b).abs() < 1.0e-5);

        let base_horiz_sq = collided[0] * collided[0] + collided[2] * collided[2];
        for step in candidates {
            let step_move = collide_with_boxes(base_box, [delta[0], step, delta[2]], &step_boxes);
            let step_horiz_sq = step_move[0] * step_move[0] + step_move[2] * step_move[2];
            if step_horiz_sq > base_horiz_sq + COLLISION_EPSILON {
                let final_delta = [
                    step_move[0],
                    step_move[1] + (base_box.min[1] - aabb.min[1]),
                    step_move[2],
                ];
                return SweepResult {
                    delta: final_delta,
                    collided_x: (final_delta[0] - delta[0]).abs() > COLLISION_EPSILON,
                    collided_y: true,
                    collided_z: (final_delta[2] - delta[2]).abs() > COLLISION_EPSILON,
                    on_ground: true,
                    stepped_up: true,
                };
            }
        }
    }

    SweepResult {
        delta: collided,
        collided_x,
        collided_y,
        collided_z,
        on_ground: collided_down,
        stepped_up: false,
    }
}

fn fluid_own_height(level: u8) -> f64 {
    if level >= 8 {
        8.0 / 9.0
    } else {
        f64::from(8 - level.min(7)) / 9.0
    }
}

fn fluid_surface_height(
    pos: BlockPos,
    kind: FluidKind,
    level: u8,
    block_at: &impl Fn(BlockPos) -> Option<i32>,
) -> f64 {
    let above = BlockPos([pos.0[0], pos.0[1] + 1, pos.0[2]]);
    if above.valid()
        && let Some(st) = block_at(above)
        && matches!(fluid_info(st), Some((k, _)) if k == kind)
    {
        return 1.0;
    }
    fluid_own_height(level)
}

/// Sample water/lava immersion depths and vanilla horizontal fluid current
/// vector across `aabb` (mirrors vanilla 26.3 `FlowingFluid.getFlow` and
/// `EntityFluidInteraction.update`).
pub fn query_fluid(aabb: Aabb, block_at: impl Fn(BlockPos) -> Option<i32>) -> FluidState {
    let shrunk = aabb.deflate(0.001);
    let min_x = shrunk.min[0].floor() as i32;
    let max_x = shrunk.max[0].ceil() as i32 - 1;
    let min_y = shrunk.min[1].floor() as i32;
    let max_y = shrunk.max[1].ceil() as i32 - 1;
    let min_z = shrunk.min[2].floor() as i32;
    let max_z = shrunk.max[2].ceil() as i32 - 1;

    let mut state = FluidState::default();

    for y in min_y..=max_y {
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                let pos = BlockPos([x, y, z]);
                if !pos.valid() {
                    continue;
                }
                let Some(block_state) = block_at(pos) else {
                    continue;
                };
                let Some((kind, level)) = fluid_info(block_state) else {
                    continue;
                };
                let own_h = fluid_own_height(level);
                let surface_y = f64::from(y) + fluid_surface_height(pos, kind, level, &block_at);
                if surface_y < shrunk.min[1] {
                    continue;
                }
                // Vanilla `EntityFluidInteraction` measures depth from `entity.getBoundingBox().minY`.
                let depth = (surface_y - aabb.min[1]).max(0.0);
                let mut cell_flow = [0.0f64; 3];
                for [dx, dz] in [[1, 0], [-1, 0], [0, 1], [0, -1]] {
                    let npos = BlockPos([x + dx, y, z + dz]);
                    if !npos.valid() {
                        continue;
                    }
                    let Some(nst) = block_at(npos) else {
                        continue;
                    };
                    let diff = match fluid_info(nst) {
                        Some((nk, nlevel)) if nk == kind => own_h - fluid_own_height(nlevel),
                        Some(_) => 0.0,
                        None if block_collision_box(npos, nst).is_none() => {
                            let below = BlockPos([x + dx, y - 1, z + dz]);
                            if below.valid()
                                && let Some(bst) = block_at(below)
                                && let Some((bk, blevel)) = fluid_info(bst)
                                && bk == kind
                            {
                                own_h - (fluid_own_height(blevel) - 8.0 / 9.0)
                            } else {
                                0.0
                            }
                        }
                        None => 0.0,
                    };
                    if diff != 0.0 {
                        cell_flow[0] += f64::from(dx) * diff;
                        cell_flow[2] += f64::from(dz) * diff;
                    }
                }
                if level >= 8 {
                    let touches_solid = [[1, 0], [-1, 0], [0, 1], [0, -1]].iter().any(|&[dx, dz]| {
                        let side = BlockPos([x + dx, y, z + dz]);
                        let side_up = BlockPos([x + dx, y + 1, z + dz]);
                        let solid = |p: BlockPos| {
                            p.valid()
                                && block_at(p).is_some_and(|st| {
                                    fluid_info(st).is_none()
                                        && block_collision_box(p, st).is_some()
                                })
                        };
                        solid(side) || solid(side_up)
                    });
                    if touches_solid {
                        let hlen = (cell_flow[0] * cell_flow[0] + cell_flow[2] * cell_flow[2]).sqrt();
                        if hlen > 1e-6 {
                            cell_flow[0] /= hlen;
                            cell_flow[2] /= hlen;
                        }
                        cell_flow[1] -= 6.0;
                    }
                }
                // Vanilla `FlowingFluid.getFlow` normalizes each cell's flow vector before returning.
                let cell_len = (cell_flow[0] * cell_flow[0]
                    + cell_flow[1] * cell_flow[1]
                    + cell_flow[2] * cell_flow[2])
                    .sqrt();
                if cell_len > 1e-6 {
                    cell_flow[0] /= cell_len;
                    cell_flow[1] /= cell_len;
                    cell_flow[2] /= cell_len;
                }
                match kind {
                    FluidKind::Water => {
                        state.in_water = true;
                        state.water_height = state.water_height.max(depth);
                        let scale = if state.water_height < 0.4 {
                            state.water_height
                        } else {
                            1.0
                        };
                        state.water_flow[0] += cell_flow[0] * scale;
                        state.water_flow[1] += cell_flow[1] * scale;
                        state.water_flow[2] += cell_flow[2] * scale;
                        state.water_samples += 1;
                    }
                    FluidKind::Lava => {
                        state.in_lava = true;
                        state.lava_height = state.lava_height.max(depth);
                        let scale = if state.lava_height < 0.4 {
                            state.lava_height
                        } else {
                            1.0
                        };
                        state.lava_flow[0] += cell_flow[0] * scale;
                        state.lava_flow[1] += cell_flow[1] * scale;
                        state.lava_flow[2] += cell_flow[2] * scale;
                        state.lava_samples += 1;
                    }
                }
            }
        }
    }

    state.flow = state.current_impulse([0.0; 3], false);
    state
}

/// Choose the closest open neighbor face for an entity trapped inside a solid
/// block, matching vanilla 26.3 `Entity.moveTowardsClosestSpace`
/// (`NORTH, SOUTH, WEST, EAST, UP`; defaults to `UP` if surrounded).
pub fn closest_open_space_direction(
    center: [f64; 3],
    block_at: impl Fn(BlockPos) -> Option<i32>,
) -> [i32; 3] {
    let pos = BlockPos([
        center[0].floor() as i32,
        center[1].floor() as i32,
        center[2].floor() as i32,
    ]);
    let local = [
        center[0] - f64::from(pos.0[0]),
        center[1] - f64::from(pos.0[1]),
        center[2] - f64::from(pos.0[2]),
    ];

    let mut best_dir = [0, 1, 0];
    let mut best_dist = f64::MAX;

    // Exact vanilla face order: NORTH, SOUTH, WEST, EAST, UP.
    for (dir, axis, positive) in [
        ([0, 0, -1], 2usize, false),
        ([0, 0, 1], 2usize, true),
        ([-1, 0, 0], 0usize, false),
        ([1, 0, 0], 0usize, true),
        ([0, 1, 0], 1usize, true),
    ] {
        let npos = BlockPos([pos.0[0] + dir[0], pos.0[1] + dir[1], pos.0[2] + dir[2]]);
        let full_block = !npos.valid()
            || match block_at(npos) {
                None => true,
                Some(st) => block_collision_box(npos, st) == Some(Aabb::unit_block(npos)),
            };
        if !full_block {
            let dist = if positive {
                1.0 - local[axis]
            } else {
                local[axis]
            };
            if dist < best_dist {
                best_dist = dist;
                best_dir = dir;
            }
        }
    }
    best_dir
}

/// 3D voxel DDA raycast from `origin` along `dir` up to `max_dist`, mirroring
/// vanilla 26.3 `BlockGetter.traverseBlocks` + per-block shape `clip`
/// (supports partial blocks such as slabs/chests/carpets and fluid surface height).
pub fn raycast_blocks(
    origin: [f64; 3],
    dir: [f64; 3],
    max_dist: f64,
    fluid_clip: FluidClip,
    block_at: impl Fn(BlockPos) -> Option<i32>,
) -> Option<RaycastHit> {
    let dir_len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    if dir_len < 1e-12 || !max_dist.is_finite() || max_dist < 0.0 {
        return None;
    }
    let dx = dir[0] / dir_len;
    let dy = dir[1] / dir_len;
    let dz = dir[2] / dir_len;
    let unit_dir = [dx, dy, dz];

    let to = [
        origin[0] + dx * max_dist,
        origin[1] + dy * max_dist,
        origin[2] + dz * max_dist,
    ];
    // Vanilla `BlockGetter.traverseBlocks` endpoint nudge (`Mth.lerp(-1e-7, ...)`).
    let lerp = |t: f64, a: f64, b: f64| a + t * (b - a);
    let from_adj = [
        lerp(-COLLISION_EPSILON, origin[0], to[0]),
        lerp(-COLLISION_EPSILON, origin[1], to[1]),
        lerp(-COLLISION_EPSILON, origin[2], to[2]),
    ];
    let to_adj = [
        lerp(-COLLISION_EPSILON, to[0], origin[0]),
        lerp(-COLLISION_EPSILON, to[1], origin[1]),
        lerp(-COLLISION_EPSILON, to[2], origin[2]),
    ];

    let clip_voxel = |pos: BlockPos| -> Option<RaycastHit> {
        if !pos.valid() {
            return None;
        }
        let state = block_at(pos)?;
        let (_, bdef, sdef) = registry().state_by_id(state)?;

        let mut block_hit: Option<(f64, [i32; 3])> = None;
        let mut fluid_hit: Option<(f64, [i32; 3])> = None;

        // 1. Block shape clip (uses `block_collision_box` for partial colliding blocks,
        //    falling back to unit cube for non-colliding interactable blocks when not ignoring them).
        let check_block = match fluid_clip {
            FluidClip::SourceOnly => sdef.collision,
            FluidClip::None => !sdef.air && !sdef.liquid,
            FluidClip::Any => !sdef.air && !sdef.liquid,
        };
        if check_block {
            let shape = if sdef.collision {
                block_collision_box(pos, state)
            } else {
                Some(Aabb::unit_block(pos))
            };
            if let Some(aabb) = shape {
                block_hit = aabb.ray_intersect(origin, unit_dir, max_dist);
            }
        }

        // 2. Fluid shape clip (source / waterlogged / any fluid depending on `FluidClip`).
        match fluid_clip {
            FluidClip::None => {}
            FluidClip::SourceOnly => {
                let is_source = (bdef.name == "minecraft:water" || bdef.name == "minecraft:lava")
                    && sdef.properties.get("level").map(String::as_str) == Some("0");
                let is_waterlogged =
                    sdef.properties.get("waterlogged").map(String::as_str) == Some("true");
                if is_source || is_waterlogged {
                    let h = if let Some((kind, level)) = fluid_info(state) {
                        fluid_surface_height(pos, kind, level, &block_at)
                    } else {
                        1.0
                    };
                    let fluid_box = Aabb::from_block_local(pos, [0.0, 0.0, 0.0], [1.0, h, 1.0]);
                    fluid_hit = fluid_box.ray_intersect(origin, unit_dir, max_dist);
                }
            }
            FluidClip::Any => {
                if let Some((kind, level)) = fluid_info(state) {
                    let h = fluid_surface_height(pos, kind, level, &block_at);
                    let fluid_box = Aabb::from_block_local(pos, [0.0, 0.0, 0.0], [1.0, h, 1.0]);
                    fluid_hit = fluid_box.ray_intersect(origin, unit_dir, max_dist);
                }
            }
        }

        let best = match (block_hit, fluid_hit) {
            (Some(b), Some(f)) => Some(if b.0 <= f.0 { b } else { f }),
            (Some(b), None) => Some(b),
            (None, Some(f)) => Some(f),
            (None, None) => None,
        }?;

        Some(RaycastHit {
            pos,
            normal: best.1,
            point: [
                origin[0] + dx * best.0,
                origin[1] + dy * best.0,
                origin[2] + dz * best.0,
            ],
            distance: best.0,
        })
    };

    let mut x = from_adj[0].floor() as i32;
    let mut y = from_adj[1].floor() as i32;
    let mut z = from_adj[2].floor() as i32;

    if let Some(hit) = clip_voxel(BlockPos([x, y, z])) {
        return Some(hit);
    }

    let sdx = to_adj[0] - from_adj[0];
    let sdy = to_adj[1] - from_adj[1];
    let sdz = to_adj[2] - from_adj[2];

    let step_x = if sdx > 0.0 {
        1
    } else if sdx < 0.0 {
        -1
    } else {
        0
    };
    let step_y = if sdy > 0.0 {
        1
    } else if sdy < 0.0 {
        -1
    } else {
        0
    };
    let step_z = if sdz > 0.0 {
        1
    } else if sdz < 0.0 {
        -1
    } else {
        0
    };

    let t_delta_x = if step_x == 0 {
        f64::MAX
    } else {
        f64::from(step_x) / sdx
    };
    let t_delta_y = if step_y == 0 {
        f64::MAX
    } else {
        f64::from(step_y) / sdy
    };
    let t_delta_z = if step_z == 0 {
        f64::MAX
    } else {
        f64::from(step_z) / sdz
    };

    let frac = |v: f64| v - v.floor();
    let mut t_max_x = if step_x == 0 {
        f64::MAX
    } else {
        t_delta_x * if step_x > 0 { 1.0 - frac(from_adj[0]) } else { frac(from_adj[0]) }
    };
    let mut t_max_y = if step_y == 0 {
        f64::MAX
    } else {
        t_delta_y * if step_y > 0 { 1.0 - frac(from_adj[1]) } else { frac(from_adj[1]) }
    };
    let mut t_max_z = if step_z == 0 {
        f64::MAX
    } else {
        t_delta_z * if step_z > 0 { 1.0 - frac(from_adj[2]) } else { frac(from_adj[2]) }
    };

    while t_max_x <= 1.0 || t_max_y <= 1.0 || t_max_z <= 1.0 {
        if t_max_x < t_max_y {
            if t_max_x < t_max_z {
                x += step_x;
                t_max_x += t_delta_x;
            } else {
                z += step_z;
                t_max_z += t_delta_z;
            }
        } else if t_max_y < t_max_z {
            y += step_y;
            t_max_y += t_delta_y;
        } else {
            z += step_z;
            t_max_z += t_delta_z;
        }
        if let Some(hit) = clip_voxel(BlockPos([x, y, z])) {
            return Some(hit);
        }
    }
    None
}

/// True if there is an unobstructed line of sight between `from` and `to`
/// (ignoring fluids and non-colliding blocks).
pub fn has_line_of_sight(
    from: [f64; 3],
    to: [f64; 3],
    block_at: impl Fn(BlockPos) -> Option<i32>,
) -> bool {
    let dir = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
    let dist = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    if dist < 1e-6 {
        return true;
    }
    raycast_blocks(from, dir, dist, FluidClip::None, |pos| {
        let st = block_at(pos)?;
        let (_, _, sdef) = registry().state_by_id(st)?;
        sdef.collision.then_some(st)
    })
    .is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::World;

    #[test]
    fn swept_aabb_stops_at_floor_wall_and_steps_up_onto_slab() {
        let world = World::new();
        world.ensure_chunk_loaded([0, 0]);
        let stone = crate::game::STONE_STATE;
        let slab = crate::game::block_by_name("stone_slab")
            .unwrap()
            .default_state;

        // Falling onto flat grass at y=63 (top y=64.0) stops cleanly at y=64.0.
        let player_box = Aabb::from_feet([4.5, 64.5, 4.5], 0.3, 1.8);
        let fall = sweep_aabb(player_box, [0.0, -1.0, 0.0], 0.6, false, |p| {
            world.block_at_if_loaded(p)
        });
        assert!(fall.collided_y && fall.on_ground && !fall.stepped_up);
        assert!((fall.delta[1] - (-0.5)).abs() < 1e-9);

        // Place a bottom slab (height 0.5) at (5, 64, 4); player with step_height=0.6 steps up!
        world.set_block(BlockPos([5, 64, 4]), slab);
        let grounded = Aabb::from_feet([4.5, 64.0, 4.5], 0.3, 1.8);
        let stepped = sweep_aabb(grounded, [0.6, 0.0, 0.0], 0.6, true, |p| {
            world.block_at_if_loaded(p)
        });
        assert!(stepped.stepped_up && stepped.on_ground);
        assert!((stepped.delta[0] - 0.6).abs() < 1e-9);
        assert!((stepped.delta[1] - 0.5).abs() < 1e-9);

        // Full 1.0-tall stone block at (6, 64, 4) blocks step_height=0.6.
        world.set_block(BlockPos([6, 64, 4]), stone);
        let blocked = sweep_aabb(
            Aabb::from_feet([5.5, 64.0, 4.5], 0.3, 1.8),
            [0.6, 0.0, 0.0],
            0.6,
            true,
            |p| world.block_at_if_loaded(p),
        );
        assert!(blocked.collided_x && !blocked.stepped_up);
        assert!((blocked.delta[0] - 0.2).abs() < 1e-9);
    }

    #[test]
    fn fluid_query_reports_water_depth_and_downstream_flow() {
        let world = World::new();
        world.ensure_chunk_loaded([0, 0]);
        let water_src = crate::game::block_by_name("water").unwrap().default_state;
        let mut props = std::collections::BTreeMap::new();
        props.insert("level".into(), "3".into());
        let water_lvl3 = registry().resolve_state("minecraft:water", &props).unwrap();

        world.set_block(BlockPos([8, 64, 8]), water_src);
        world.set_block(BlockPos([9, 64, 8]), water_lvl3);

        let drop_box = Aabb::from_feet([8.5, 64.1, 8.5], 0.125, 0.25);
        let fluid = query_fluid(drop_box, |p| world.block_at_if_loaded(p));
        assert!(fluid.in_water && !fluid.in_lava);
        assert!(fluid.water_height > 0.7);
        assert!(
            fluid.flow[0] > 0.0,
            "water should push toward lower level at +X, got {:?}",
            fluid.flow
        );
    }

    #[test]
    fn raycast_hits_block_face_and_line_of_sight_detects_wall() {
        let world = World::new();
        world.ensure_chunk_loaded([0, 0]);
        world.set_block(BlockPos([5, 65, 5]), crate::game::STONE_STATE);

        let hit = raycast_blocks([3.5, 65.5, 5.5], [1.0, 0.0, 0.0], 5.0, FluidClip::None, |p| {
            world.block_at_if_loaded(p)
        })
        .expect("ray should hit stone block");
        assert_eq!(hit.pos, BlockPos([5, 65, 5]));
        assert_eq!(hit.normal, [-1, 0, 0]);
        assert!((hit.distance - 1.5).abs() < 1e-6);

        assert!(!has_line_of_sight(
            [3.5, 65.5, 5.5],
            [7.5, 65.5, 5.5],
            |p| world.block_at_if_loaded(p)
        ));
        assert!(has_line_of_sight(
            [3.5, 66.5, 5.5],
            [7.5, 66.5, 5.5],
            |p| world.block_at_if_loaded(p)
        ));

        // Partial-block raycast & line-of-sight: bottom slab (y=64.0..64.5) blocks
        // y=64.25 but lets a horizontal ray at y=64.75 pass cleanly over it.
        let slab = crate::game::block_by_name("stone_slab")
            .unwrap()
            .default_state;
        world.set_block(BlockPos([5, 64, 8]), slab);
        let hit_low = raycast_blocks([3.5, 64.25, 8.5], [1.0, 0.0, 0.0], 5.0, FluidClip::None, |p| {
            world.block_at_if_loaded(p)
        })
        .expect("low ray should hit bottom slab");
        assert_eq!(hit_low.pos, BlockPos([5, 64, 8]));
        assert_eq!(hit_low.normal, [-1, 0, 0]);

        assert!(
            raycast_blocks([3.5, 64.75, 8.5], [1.0, 0.0, 0.0], 5.0, FluidClip::None, |p| {
                world.block_at_if_loaded(p)
            })
            .is_none(),
            "high ray above bottom slab must pass through open upper half"
        );
        assert!(has_line_of_sight(
            [3.5, 64.75, 8.5],
            [7.5, 64.75, 8.5],
            |p| world.block_at_if_loaded(p)
        ));
    }

    #[test]
    fn vanilla_fluid_shallow_scaling_stationary_boost_and_closest_space_escape() {
        let world = World::new();
        world.ensure_chunk_loaded([0, 0]);
        let water_src = crate::game::block_by_name("water").unwrap().default_state;
        let mut props = std::collections::BTreeMap::new();
        props.insert("level".into(), "4".into());
        let water_lvl4 = registry().resolve_state("minecraft:water", &props).unwrap();
        world.set_block(BlockPos([10, 64, 10]), water_src);
        world.set_block(BlockPos([11, 64, 10]), water_lvl4);

        // Shallow immersion (< 0.4): player flow is scaled down by immersion height,
        // while stationary entities still receive vanilla's 0.0045 minimum push.
        let shallow_box = Aabb::from_feet([10.5, 64.75, 10.5], 0.125, 0.25);
        let shallow = query_fluid(shallow_box, |p| world.block_at_if_loaded(p));
        assert!(shallow.water_height > 0.0 && shallow.water_height < 0.4);
        let moving_player_push = shallow.current_impulse([0.1, 0.0, 0.0], true);
        let stationary_player_push = shallow.current_impulse([0.0, 0.0, 0.0], true);
        assert!(
            moving_player_push[0] > 0.0 && moving_player_push[0] < 0.0045,
            "shallow moving player flow should scale down by depth, got {:?}",
            moving_player_push
        );
        assert!(
            (stationary_player_push[0] - 0.0045).abs() < 1e-6,
            "stationary entity should get vanilla 0.0045 minimum push, got {:?}",
            stationary_player_push
        );

        // Trapped in solid stone at (2, 65, 2) near east face (x=2.9) -> chooses EAST (+1, 0, 0).
        world.set_block(BlockPos([2, 65, 2]), crate::game::STONE_STATE);
        assert_eq!(
            closest_open_space_direction([2.9, 65.5, 2.5], |p| world.block_at_if_loaded(p)),
            [1, 0, 0]
        );
        // Near north face (z=2.1) -> chooses NORTH (0, 0, -1).
        assert_eq!(
            closest_open_space_direction([2.5, 65.5, 2.1], |p| world.block_at_if_loaded(p)),
            [0, 0, -1]
        );
        // Surrounded horizontally by full stone -> chooses UP (0, 1, 0).
        for [dx, dz] in [[1, 0], [-1, 0], [0, 1], [0, -1]] {
            world.set_block(BlockPos([2 + dx, 65, 2 + dz]), crate::game::STONE_STATE);
        }
        assert_eq!(
            closest_open_space_direction([2.9, 65.1, 2.5], |p| world.block_at_if_loaded(p)),
            [0, 1, 0]
        );
    }
}
