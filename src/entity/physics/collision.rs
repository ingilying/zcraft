//! Block collision queries shared by server-driven entities.
use super::CollisionResult;
use crate::core::{Aabb, BlockPos, BlockStateTable, Direction, GameRegistries, TagRegistry, Vec3};
use crate::entity::{MobKind, PlayerData};
use crate::world::BlockCollisionTable;
use smallvec::SmallVec;
use std::sync::OnceLock;

const EPS: f64 = 1e-7;
const FULL_BLOCK: [[f64; 6]; 1] = [[0., 0., 0., 1., 1., 1.]];

/// Paper WorldBorder's default extent. The command teleport coordinate
/// range is intentionally separate from the collision planes.
const BORDER: f64 = 29_999_984.;

fn crosses_border(b: Aabb) -> bool {
    b.min_x < -BORDER - EPS
        || b.max_x > BORDER + EPS
        || b.min_z < -BORDER - EPS
        || b.max_z > BORDER + EPS
}

fn add_border_planes(swept: Aabb, boxes: &mut SmallVec<[Aabb; 8]>) {
    if !crosses_border(swept) {
        return;
    }
    // Feed the planes into the normal sweep so a clipped axis neither changes
    // the axis order nor cancels motion parallel to the wall.
    let inf = f64::INFINITY;
    if swept.min_x < -BORDER {
        boxes.push(Aabb::new(-inf, -inf, -inf, -BORDER, inf, inf));
    }
    if swept.max_x > BORDER {
        boxes.push(Aabb::new(BORDER, -inf, -inf, inf, inf, inf));
    }
    if swept.min_z < -BORDER {
        boxes.push(Aabb::new(-inf, -inf, -inf, inf, inf, -BORDER));
    }
    if swept.max_z > BORDER {
        boxes.push(Aabb::new(-inf, -inf, BORDER, inf, inf, inf));
    }
}

impl CollisionResult {
    /// Stop only the blocked horizontal components. Vertical restitution is entity-specific.
    pub(crate) fn stop_blocked_axes(&self, velocity: &mut Vec3) {
        if (self.delta.x - velocity.x).abs() > 1e-9 {
            velocity.x = 0.;
        }
        if (self.delta.z - velocity.z).abs() > 1e-9 {
            velocity.z = 0.;
        }
    }
}

/// Compatibility entry point for worlds containing only full cubes.
pub fn resolve_aabb_movement(
    body: Aabb,
    delta: Vec3,
    mut is_solid: impl FnMut(BlockPos) -> bool,
) -> CollisionResult {
    resolve(body, delta, 0., false, |pos| {
        if is_solid(pos) {
            (0, &FULL_BLOCK)
        } else {
            (0, &[])
        }
    })
}

/// Inputs used by Paper's EntityCollisionContext. The feet height comes from
/// the box being tested, so support probes and sweeps can share this value.
#[derive(Clone, Copy, Default)]
pub(crate) struct CollisionContext {
    descending: bool,
    stay_on_edge: bool,
    boots: Option<u32>,
    mob: Option<MobKind>,
    fall_distance: f64,
}

#[derive(Clone, Copy)]
enum ShapeKind {
    Static,
    Scaffolding { bottom: bool },
    PowderSnow,
}

impl CollisionContext {
    pub(crate) fn player(player: &PlayerData, fall_distance: f64) -> Self {
        let feet = player.inventory.get(8);
        Self {
            descending: player.sneaking,
            stay_on_edge: player.sneaking && !player.flying,
            boots: (!feet.is_empty()).then_some(feet.item_id),
            fall_distance,
            ..Self::default()
        }
    }

    pub(crate) fn mob(kind: MobKind, fall_distance: f64) -> Self {
        Self {
            mob: Some(kind),
            fall_distance,
            ..Self::default()
        }
    }

    // Keep registry and tag lookups off the normal movement path.
    fn powder_snow_shape(self, above: bool) -> &'static [[f64; 6]] {
        const IMPACT: [[f64; 6]; 1] = [[0., 0., 0., 1., 0.9_f32 as f64, 1.]];
        if self.fall_distance > 2.5 {
            return &IMPACT;
        }
        if !above || self.descending {
            return &[];
        }
        let walks = self.boots.is_some_and(|id| {
            GameRegistries::global()
                .items
                .get_key_by_id(id)
                .is_some_and(|key| key.namespace() == "minecraft" && key.path() == "leather_boots")
        }) || self.mob.is_some_and(|kind| {
            TagRegistry::global().has_entity_tag(
                "minecraft:powder_snow_walkable_mobs",
                kind.entity_type_name(),
            )
        });
        if walks { &FULL_BLOCK } else { &[] }
    }

    fn shapes(self, feet: f64) -> impl Fn(BlockPos, u32) -> &'static [[f64; 6]] {
        static KINDS: OnceLock<Vec<ShapeKind>> = OnceLock::new();
        let kinds = KINDS.get_or_init(|| {
            let regs = GameRegistries::global();
            let props = BlockStateTable::global();
            (0..regs.total_block_states())
                .map(|state| match regs.block_name_static_from_state(state) {
                    Some("minecraft:scaffolding") => ShapeKind::Scaffolding {
                        bottom: props.has_property(state, "bottom", "true")
                            && !props.has_property(state, "distance", "0"),
                    },
                    Some("minecraft:powder_snow") => ShapeKind::PowderSnow,
                    _ => ShapeKind::Static,
                })
                .collect()
        });
        let table = BlockCollisionTable::global();
        move |pos, state| {
            const BOTTOM: [[f64; 6]; 1] = [[0., 0., 0., 1., 0.125, 1.]];
            let above = |height: f64| feet > f64::from(pos.y) + height - f64::from(1e-5_f32);
            match kinds.get(state as usize) {
                Some(ShapeKind::Scaffolding { bottom }) => {
                    if !self.descending && above(1.) {
                        // The exported empty-context shape is the stable top and four posts.
                        table.boxes(state)
                    } else if *bottom && above(0.) {
                        &BOTTOM
                    } else {
                        &[]
                    }
                }
                Some(ShapeKind::PowderSnow) => self.powder_snow_shape(above(1.)),
                _ => table.boxes(state),
            }
        }
    }

    pub(crate) fn intersects_blocks(
        self,
        body: Aabb,
        mut state: impl FnMut(BlockPos) -> u32,
    ) -> bool {
        let shapes = self.shapes(body.min_y);
        let table = BlockCollisionTable::global();
        crosses_border(body)
            || candidate_blocks(body).any(|p| {
                let s = state(p);
                shapes(p, s)
                    .iter()
                    .any(|shape| body.intersects(&table.world_box_at(s, *shape, p)))
            })
    }

    /// PowderSnowBlock.fallOn plays a sound without applying ordinary fall damage.
    /// Check the surface under the footprint, including landings across a block edge.
    pub(crate) fn landed_on_powder_snow(
        self,
        body: Aabb,
        mut state: impl FnMut(BlockPos) -> u32,
    ) -> bool {
        let y = (body.min_y - 1e-5).floor() as i32;
        let regs = GameRegistries::global();
        for x in (body.min_x + EPS).floor() as i32..=(body.max_x - EPS).floor() as i32 {
            for z in (body.min_z + EPS).floor() as i32..=(body.max_z - EPS).floor() as i32 {
                if regs.block_name_static_from_state(state(BlockPos::new(x, y, z)))
                    == Some("minecraft:powder_snow")
                {
                    let local_y = body.min_y - f64::from(y);
                    return self
                        .powder_snow_shape(local_y > 1. - f64::from(1e-5_f32))
                        .first()
                        .is_some_and(|shape| (local_y - shape[4]).abs() <= 1e-5);
                }
            }
        }
        false
    }

    /// Player.maybeBackOffFromEdge tests the footprint below the feet, first
    /// along each axis and then diagonally. Only client motion uses this check.
    pub(crate) fn edge_motion(
        self,
        body: Aabb,
        mut delta: Vec3,
        step: f64,
        grounded: bool,
        mut state: impl FnMut(BlockPos) -> u32,
    ) -> Vec3 {
        if !self.stay_on_edge || delta.y > 0. || (delta.x == 0. && delta.z == 0.) {
            return delta;
        }
        let shapes = self.shapes(body.min_y);
        let table = BlockCollisionTable::global();
        let mut supported = |x: f64, z: f64, depth: f64| {
            let probe = Aabb::new(
                body.min_x + x + EPS,
                body.min_y - depth - EPS,
                body.min_z + z + EPS,
                body.max_x + x - EPS,
                body.min_y,
                body.max_z + z - EPS,
            );
            candidate_blocks(probe).any(|pos| {
                let s = state(pos);
                shapes(pos, s)
                    .iter()
                    .any(|shape| probe.intersects(&table.world_box_at(s, *shape, pos)))
            })
        };
        if !grounded
            && (self.fall_distance >= step || !supported(0., 0., step - self.fall_distance))
        {
            return delta;
        }
        let shrink = |v: f64| {
            if v.abs() <= 0.05 {
                0.
            } else {
                v - 0.05_f64.copysign(v)
            }
        };
        while delta.x != 0. && !supported(delta.x, 0., step) {
            delta.x = shrink(delta.x);
        }
        while delta.z != 0. && !supported(0., delta.z, step) {
            delta.z = shrink(delta.z);
        }
        while delta.x != 0. && delta.z != 0. && !supported(delta.x, delta.z, step) {
            delta.x = shrink(delta.x);
            delta.z = shrink(delta.z);
        }
        delta
    }

    pub(crate) fn resolve(
        self,
        body: Aabb,
        delta: Vec3,
        step: f64,
        grounded: bool,
        mut state: impl FnMut(BlockPos) -> u32,
    ) -> CollisionResult {
        let shapes = self.shapes(body.min_y);
        resolve(body, delta, step, grounded, |pos| {
            let s = state(pos);
            (s, shapes(pos, s))
        })
    }
}

pub(crate) fn resolve_block_movement(
    body: Aabb,
    delta: Vec3,
    step: f64,
    grounded: bool,
    state: impl FnMut(BlockPos) -> u32,
) -> CollisionResult {
    CollisionContext::default().resolve(body, delta, step, grounded, state)
}

// Paper 26.3 shapes extend up to 0.25 beyond a cell and 0.5 above it.
fn candidate_blocks(bounds: Aabb) -> impl Iterator<Item = BlockPos> {
    let x = (bounds.min_x - 0.25).floor() as i32..=(bounds.max_x + 0.25).floor() as i32;
    let y = (bounds.min_y - 0.5).floor() as i32..=(bounds.max_y + 0.25).floor() as i32;
    let z = (bounds.min_z - 0.25).floor() as i32..=(bounds.max_z + 0.25).floor() as i32;
    y.flat_map(move |by| {
        let xs = x.clone();
        z.clone()
            .flat_map(move |bz| xs.clone().map(move |bx| BlockPos::new(bx, by, bz)))
    })
}

/// ServerGamePacketListenerImpl.hasNewCollision: a player may already be
/// embedded in a shape (e.g. after a block update). Only new contacts block exit.
pub(crate) fn has_new_block_collision(
    context: CollisionContext,
    old: Aabb,
    new: Aabb,
    mut state: impl FnMut(BlockPos) -> u32,
) -> bool {
    let inset = |b: Aabb| {
        Aabb::new(
            b.min_x + 1e-5,
            b.min_y + 1e-5,
            b.min_z + 1e-5,
            b.max_x - 1e-5,
            b.max_y - 1e-5,
            b.max_z - 1e-5,
        )
    };
    let shapes = context.shapes(new.min_y);
    let table = BlockCollisionTable::global();
    let old = inset(old);
    let new = inset(new);
    if crosses_border(new) && !crosses_border(old) {
        return true;
    }
    candidate_blocks(new).any(|pos| {
        let s = state(pos);
        shapes(pos, s).iter().any(|shape| {
            let bb = table.world_box_at(s, *shape, pos);
            new.intersects(&bb) && !old.intersects(&bb)
        })
    })
}

/// Return the first block contact along the flight segment. Split long rays
/// so candidate volume grows linearly even for diagonal flights.
pub(crate) fn first_block_hit(
    from: Vec3,
    to: Vec3,
    state: impl FnMut(BlockPos) -> u32,
) -> Option<f64> {
    first_block_contact(from, to, state).map(|(t, _)| t)
}

pub(crate) fn first_block_contact(
    from: Vec3,
    to: Vec3,
    state: impl FnMut(BlockPos) -> u32,
) -> Option<(f64, Vec3)> {
    let (t, _, face) = first_block_face(from, to, false, state)?;
    let (x, y, z) = face.step();
    Some((t, Vec3::new(x.into(), y.into(), z.into())))
}

/// Buckets need the owning block and the face actually struck. Empty buckets
/// also clip against source fluid up to its local surface, never flowing cells.
pub(crate) fn first_block_face(
    from: Vec3,
    to: Vec3,
    include_sources: bool,
    mut state: impl FnMut(BlockPos) -> u32,
) -> Option<(f64, BlockPos, Direction)> {
    let table = BlockCollisionTable::global();
    let delta = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
    let parts = (delta.length_squared().sqrt() / 3.).ceil().max(1.) as u32;
    let mut start = from;
    for part in 1..=parts {
        let t = f64::from(part) / f64::from(parts);
        let end = Vec3::new(
            from.x + t * delta.x,
            from.y + t * delta.y,
            from.z + t * delta.z,
        );
        let bounds = Aabb::new(start.x, start.y, start.z, end.x, end.y, end.z);
        let mut nearest: Option<(f64, BlockPos, Direction)> = None;
        for pos in candidate_blocks(bounds) {
            let s = state(pos);
            let source = if include_sources
                && let Some(cell) = super::fluid_cell(s).filter(|c| c.level == 0)
            {
                let surface = super::fluid_surface(cell, pos, state(pos.offset(0, 1, 0)));
                let x = f64::from(pos.x);
                let z = f64::from(pos.z);
                Some(Aabb::new(x, f64::from(pos.y), z, x + 1., surface, z + 1.))
            } else {
                None
            };
            let shapes = if include_sources
                && GameRegistries::global().block_name_static_from_state(s)
                    == Some("minecraft:powder_snow")
            {
                &FULL_BLOCK[..]
            } else {
                table.boxes(s)
            };
            let colliders = shapes
                .iter()
                .map(|&shape| table.world_box_at(s, shape, pos));
            for bb in colliders.chain(source) {
                if let Some(hit) = crate::entity::segment_aabb_intersect(start, end, bb, 0.)
                    && nearest.is_none_or(|(t, _, _)| hit < t)
                {
                    let point = Vec3::new(
                        start.x + (end.x - start.x) * hit,
                        start.y + (end.y - start.y) * hit,
                        start.z + (end.z - start.z) * hit,
                    );
                    let face = [
                        ((point.x - bb.min_x).abs(), Direction::West),
                        ((point.x - bb.max_x).abs(), Direction::East),
                        ((point.y - bb.min_y).abs(), Direction::Down),
                        ((point.y - bb.max_y).abs(), Direction::Up),
                        ((point.z - bb.min_z).abs(), Direction::North),
                        ((point.z - bb.max_z).abs(), Direction::South),
                    ]
                    .into_iter()
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .unwrap()
                    .1;
                    nearest = Some((hit, pos, face));
                }
            }
        }
        if let Some((hit, pos, face)) = nearest {
            return Some(((f64::from(part - 1) + hit) / f64::from(parts), pos, face));
        }
        start = end;
    }
    None
}
fn resolve(
    body: Aabb,
    delta: Vec3,
    step: f64,
    grounded: bool,
    mut shapes: impl FnMut(BlockPos) -> (u32, &'static [[f64; 6]]),
) -> CollisionResult {
    let can_step = step > 0. && (grounded || delta.y < 0.) && (delta.x != 0. || delta.z != 0.);
    let swept = Aabb::new(
        body.min_x + delta.x.min(0.),
        body.min_y + delta.y.min(if can_step { -1e-5 } else { 0. }),
        body.min_z + delta.z.min(0.),
        body.max_x + delta.x.max(0.),
        body.max_y + delta.y.max(if can_step { step } else { 0. }),
        body.max_z + delta.z.max(0.),
    );
    // Include shapes projecting out of their block (e.g. fences and moving pistons).
    let mut boxes = SmallVec::<[Aabb; 8]>::new();
    add_border_planes(swept, &mut boxes);
    let table = BlockCollisionTable::global();
    for pos in candidate_blocks(swept) {
        let (state, shapes) = shapes(pos);
        for &shape in shapes {
            let bb = table.world_box_at(state, shape, pos);
            if swept.intersects(&bb) {
                boxes.push(bb);
            }
        }
    }
    let mut moved = sweep(body, delta, &boxes);
    let landed = delta.y < 0. && moved.y > delta.y;
    if can_step && (grounded || landed) && (moved.x != delta.x || moved.z != delta.z) {
        // Paper Entity.collide tries the lowest height that improves horizontal progress.
        let base_y = if landed { moved.y } else { 0. };
        let base = offset_aabb(body, 0., base_y, 0.);
        // Moonrise.calculateStepHeights uses both faces, in float precision.
        // A grounded jump under an overhang may make progress at height zero.
        let mut heights: SmallVec<[f32; 8]> = boxes
            .iter()
            .flat_map(|b| [b.min_y, b.max_y])
            .map(|y| (y - base.min_y) as f32)
            .filter(|&h| h >= 0. && h != moved.y as f32 && h <= step as f32)
            .collect();
        heights.sort_unstable_by(f32::total_cmp);
        heights.dedup();
        for height in heights {
            let candidate = sweep(base, Vec3::new(delta.x, f64::from(height), delta.z), &boxes);
            if candidate.x * candidate.x + candidate.z * candidate.z
                > moved.x * moved.x + moved.z * moved.z
            {
                moved = Vec3::new(candidate.x, base_y + candidate.y, candidate.z);
                break;
            }
        }
    }
    let vertical_collision = (moved.y - delta.y).abs() > 1e-9;
    CollisionResult {
        delta: moved,
        on_ground: vertical_collision && (delta.y < 0. || moved.y > delta.y),
        horizontal_collision: (moved.x - delta.x).abs() > 1e-9 || (moved.z - delta.z).abs() > 1e-9,
        vertical_collision,
    }
}

// Each axis sees the box translated by all preceding axes.
fn sweep(body: Aabb, delta: Vec3, boxes: &[Aabb]) -> Vec3 {
    let mut min = [body.min_x, body.min_y, body.min_z];
    let mut max = [body.max_x, body.max_y, body.max_z];
    let mut d = [delta.x, delta.y, delta.z];
    let order = if delta.x.abs() < delta.z.abs() {
        [1, 2, 0]
    } else {
        [1, 0, 2]
    };
    for axis in order {
        if d[axis] == 0. {
            continue;
        }
        let u = (axis + 1) % 3;
        let v = (axis + 2) % 3;
        for b in boxes {
            let lo = [b.min_x, b.min_y, b.min_z];
            let hi = [b.max_x, b.max_y, b.max_z];
            if max[u] <= lo[u] + EPS
                || min[u] >= hi[u] - EPS
                || max[v] <= lo[v] + EPS
                || min[v] >= hi[v] - EPS
            {
                continue;
            }
            if d[axis] > 0. && max[axis] <= lo[axis] + EPS {
                d[axis] = d[axis].min((lo[axis] - max[axis]).max(0.));
            } else if d[axis] < 0. && min[axis] >= hi[axis] - EPS {
                d[axis] = d[axis].max((hi[axis] - min[axis]).min(0.));
            }
            if d[axis] == 0. {
                break;
            }
        }
        min[axis] += d[axis];
        max[axis] += d[axis];
    }
    Vec3::new(d[0], d[1], d[2])
}

pub(crate) fn offset_aabb(a: Aabb, dx: f64, dy: f64, dz: f64) -> Aabb {
    Aabb::new(
        a.min_x + dx,
        a.min_y + dy,
        a.min_z + dz,
        a.max_x + dx,
        a.max_y + dy,
        a.max_z + dz,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLAB: [[f64; 6]; 1] = [[0., 0., 0., 1., 0.5, 1.]];

    fn vertical(context: CollisionContext, state: u32, feet: f64, dy: f64) -> CollisionResult {
        let body = Aabb::new(0.2, feet, 0.2, 0.8, feet + 1.8, 0.8);
        context.resolve(body, Vec3::new(0., dy, 0.), 0., false, |pos| {
            if pos == BlockPos::ZERO { state } else { 0 }
        })
    }

    #[test]
    fn scaffolding_selects_top_bottom_or_empty_from_feet_and_intent() {
        let scaffold = |distance, bottom| {
            BlockStateTable::global()
                .state_id_from_str_pairs(
                    "minecraft:scaffolding",
                    &[
                        ("distance", distance),
                        ("bottom", bottom),
                        ("waterlogged", "true"),
                    ],
                )
                .unwrap()
        };
        let supported = scaffold("0", "false");
        let hanging = scaffold("1", "true");
        let upright = CollisionContext::default();
        let descending = CollisionContext {
            descending: true,
            ..upright
        };
        for state in [supported, hanging] {
            let landing = vertical(upright, state, 1.25, -0.5);
            assert_eq!(landing.delta.y, -0.25);
            assert!(
                landing.on_ground && landing.vertical_collision && !landing.horizontal_collision
            );
            assert_eq!(vertical(upright, state, -2., 3.5).delta.y, 3.5);
        }
        assert_eq!(vertical(descending, hanging, 1., -1.2).delta.y, -0.875);
        for state in [supported, scaffold("0", "true"), scaffold("1", "false")] {
            assert!(!vertical(descending, state, 1., -1.2).on_ground);
        }
        assert!(!upright.shapes(1. - 0.000009)(BlockPos::ZERO, supported).is_empty());
        assert!(upright.shapes(1. - 0.000011)(BlockPos::ZERO, supported).is_empty());
    }

    #[test]
    fn powder_snow_impact_precedes_walking_and_descending() {
        let snow = GameRegistries::global()
            .block_state_id("minecraft:powder_snow")
            .unwrap();
        let walker = CollisionContext::mob(MobKind::Endermite, 2.5);
        let normal = CollisionContext::mob(MobKind::Pig, 2.5);
        assert_eq!(vertical(walker, snow, 1.5, -1.).delta.y, -0.5);
        assert!(!vertical(normal, snow, 1.5, -1.).on_ground);
        assert!(!vertical(walker, snow, 0.9, -1.).on_ground);
        for base in [walker, normal] {
            let impact = CollisionContext {
                descending: true,
                fall_distance: 2.50001,
                ..base
            };
            let hit = vertical(impact, snow, 1.5, -1.);
            assert!(hit.on_ground && hit.vertical_collision);
            assert_eq!(hit.delta.y, f64::from(0.9_f32) - 1.5);
        }
    }

    #[test]
    fn sneaking_checks_both_axes_and_the_corner_without_trapping_jumps() {
        let body = Aabb::new(15.2, 1., -0.8, 15.8, 2.5, -0.2);
        let ctx = CollisionContext {
            stay_on_edge: true,
            descending: true,
            ..Default::default()
        };
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        let floor = |p: BlockPos| match (p.x, p.y, p.z) {
            (15, 0, -1 | 0) | (16, 0, -1) => stone,
            _ => 0,
        };
        let diagonal = Vec3::new(1., 0., 1.);
        for delta in [
            Vec3::new(1., 0., 0.),
            Vec3::new(0., 0., 1.),
            Vec3::new(1., 0.1, 1.),
        ] {
            assert_eq!(ctx.edge_motion(body, delta, 0.6, true, floor), delta);
        }
        let adjusted = ctx.edge_motion(body, diagonal, 0.6, true, floor);
        assert!((adjusted.x - 0.75).abs() < EPS && (adjusted.z - 0.75).abs() < EPS);
        let airborne = offset_aabb(body, 0., 0.2, 0.);
        assert_eq!(
            ctx.edge_motion(airborne, diagonal, 0.6, false, floor),
            adjusted
        );
        let falling = CollisionContext {
            fall_distance: 0.5,
            ..ctx
        };
        assert_eq!(
            falling.edge_motion(airborne, diagonal, 0.6, false, floor),
            diagonal
        );
        let flying = CollisionContext {
            stay_on_edge: false,
            ..ctx
        };
        assert_eq!(
            flying.edge_motion(body, diagonal, 0.6, true, floor),
            diagonal
        );
    }

    #[test]
    fn sneaking_keeps_half_steps_but_backs_away_from_a_full_drop() {
        let body = Aabb::new(0.2, 1., 0.2, 0.8, 2.5, 0.8);
        let ctx = CollisionContext {
            stay_on_edge: true,
            descending: true,
            ..Default::default()
        };
        let regs = GameRegistries::global();
        let stone = regs.block_state_id("minecraft:stone").unwrap();
        let slab = regs.block_state_id("minecraft:stone_slab").unwrap();
        let delta = Vec3::new(1., -0.1, 0.);
        for (next, expected) in [(slab, 1.), (0, 0.75)] {
            let adjusted = ctx.edge_motion(body, delta, 0.6, true, |p| match (p.x, p.y, p.z) {
                (0, 0, 0) | (1, -1, 0) => stone,
                (1, 0, 0) => next,
                _ => 0,
            });
            assert!((adjusted.x - expected).abs() < EPS);
            assert_eq!(adjusted.y, delta.y);
        }
    }

    #[test]
    fn landing_can_step_under_low_ceiling_and_stop_at_next_wall() {
        // Only 0.55 blocks of clearance. A fixed 0.6-block lift would fail.
        let body = Aabb::new(0.2, 0., 0.2, 0.8, 1.45, 0.8);
        for (start_y, grounded) in [(0., true), (0.1, false)] {
            let mut velocity = Vec3::new(1.6, -0.2, 0.1);
            let result = resolve(
                offset_aabb(body, 0., start_y, 0.),
                velocity,
                0.6,
                grounded,
                |p| match (p.x, p.y, p.z) {
                    (_, -1 | 2, 0) | (2, 0, 0) => (0, &FULL_BLOCK),
                    (1, 0, 0) => (0, &SLAB),
                    _ => (0, &[]),
                },
            );
            assert!(result.on_ground && result.horizontal_collision);
            assert!((result.delta.y + start_y - 0.5).abs() < EPS);
            assert!((result.delta.x - 1.2).abs() < EPS);
            result.stop_blocked_axes(&mut velocity);
            assert_eq!(velocity, Vec3::new(0., -0.2, 0.1));
        }
    }

    #[test]
    fn armor_stand_step_matches_paper_at_two_ceiling_heights() {
        let body = Aabb::new(2.25, 101., 2.25, 2.75, 101. + f64::from(1.975_f32), 2.75);
        let regs = GameRegistries::global();
        let stone = regs.block_state_id("minecraft:stone").unwrap();
        let bottom = regs.block_state_id("minecraft:stone_slab").unwrap();
        let top = BlockStateTable::global()
            .state_id_from_str_pairs("minecraft:stone_slab", &[("type", "top")])
            .unwrap();
        for (ceiling, dx, dy) in [(top, 1., 0.5), (stone, 0.25, 0.)] {
            let hit =
                resolve_block_movement(body, Vec3::new(1., -0.1, 0.), 0.6, true, |pos| {
                    match (pos.x, pos.y, pos.z) {
                        (2..=3, 100, 2) => stone,
                        (3, 101, 2) => bottom,
                        (2..=3, 103, 2) => ceiling,
                        _ => 0,
                    }
                });
            assert_eq!(hit.delta, Vec3::new(dx, dy, 0.));
            assert_eq!(hit.horizontal_collision, ceiling == stone);
            assert!(hit.vertical_collision && hit.on_ground);
        }
    }

    #[test]
    fn low_overhang_allows_level_progress_but_not_an_obstructed_step() {
        let body = Aabb::new(0.2, 0., 0.2, 0.8, 1.8, 0.8);
        for slab in [false, true] {
            let hit = resolve(body, Vec3::new(1., 0.3, 0.), 0.6, true, |p| {
                match (p.x, p.y, p.z) {
                    (_, -1, 0) | (1, 2, 0) => (0, &FULL_BLOCK),
                    (1, 0, 0) if slab => (0, &SLAB),
                    _ => (0, &[]),
                }
            });
            assert_eq!(hit.horizontal_collision, slab);
            assert_eq!(hit.vertical_collision, !slab);
            assert!(!hit.on_ground);
            assert!((hit.delta.x - if slab { 0.2 } else { 1. }).abs() < EPS);
            assert_eq!(hit.delta.y, if slab { 0.3 } else { 0. });
        }
    }

    #[test]
    fn diagonal_corner_clips_the_second_axis_at_chunk_seams() {
        for (x, z, dx, dz, wall_x, expected_x, expected_z) in [
            (15.5, 13.5, 1., 1., 16, 1., 0.375),
            (0.5, 12.5, -2., 2.1, -1, -0.375, 2.1),
        ] {
            let body = Aabb::new(x - 0.125, 80.5, z - 0.125, x + 0.125, 80.75, z + 0.125);
            let hit = resolve_aabb_movement(body, Vec3::new(dx, -0.04, dz), |pos| {
                pos == BlockPos::new(wall_x, 80, 14)
            });
            assert_eq!(hit.delta, Vec3::new(expected_x, -0.04, expected_z));
            assert!(hit.horizontal_collision && !hit.on_ground && !hit.vertical_collision);
        }
    }

    #[test]
    fn airborne_motion_does_not_step_without_landing() {
        let body = Aabb::new(0.2, 0.1, 0.2, 0.8, 1.9, 0.8);
        let hit = resolve(body, Vec3::new(1., -0.05, 0.), 0.6, false, |p| {
            if p == BlockPos::new(1, 0, 0) {
                (0, &SLAB)
            } else {
                (0, &[])
            }
        });
        assert!(!hit.on_ground);
        assert!((hit.delta.x - 0.2).abs() < EPS);
        assert_eq!(hit.delta.y, -0.05);
    }

    #[test]
    fn world_border_stops_outward_motion_and_preserves_sliding() {
        for sign in [-1., 1.] {
            let near = (BORDER - 0.5) * sign;
            for (x, z, dx, dz, clipped_x, clipped_z) in [
                (near, 5.5, sign, 0.25, sign * 0.375, 0.25),
                (5.5, near, 0.25, sign, 0.25, sign * 0.375),
                (near, near, sign, sign, sign * 0.375, sign * 0.375),
            ] {
                let body = Aabb::new(x - 0.125, 90.5, z - 0.125, x + 0.125, 90.75, z + 0.125);
                let hit = resolve_block_movement(body, Vec3::new(dx, -0.04, dz), 0., false, |_| 0);
                assert_eq!(hit.delta, Vec3::new(clipped_x, -0.04, clipped_z));
                assert!(hit.horizontal_collision && !hit.vertical_collision && !hit.on_ground);
            }
        }
    }

    #[test]
    fn player_path_next_to_pointed_dripstone_uses_per_position_offset() {
        let regs = GameRegistries::global();
        let pointed = regs.block_state_id("minecraft:pointed_dripstone").unwrap();
        let table = BlockCollisionTable::global();
        let base = table.boxes(pointed);
        assert!(!base.is_empty());
        // Pick a position whose XZ offset shifts the shape east/north of the origin-baked box.
        let pos = (1..=16)
            .flat_map(|x| (1..=16).map(move |z| BlockPos::new(x, 0, z)))
            .find(|p| {
                let off = table.offset(pointed, *p);
                off[2] > 0.1
            })
            .expect("position with positive Z offset");
        let off = table.offset(pointed, pos);
        let old_origin_offset = table.offset(pointed, BlockPos::ZERO);
        let old_box = Aabb::new(
            f64::from(pos.x) + base[0][0] + old_origin_offset[0],
            base[0][1],
            f64::from(pos.z) + base[0][2] + old_origin_offset[2],
            f64::from(pos.x) + base[0][3] + old_origin_offset[0],
            base[0][4],
            f64::from(pos.z) + base[0][5] + old_origin_offset[2],
        );
        let actual_box = table.world_box_at(pointed, base[0], pos);
        assert!((actual_box.min_z - off[2] - old_box.min_z + old_origin_offset[2]).abs() < 1e-9);

        // Body sits in the strip covered by the old origin-baked box but clear of the real offset box.
        let body = Aabb::new(
            f64::from(pos.x) + 0.4,
            0.0,
            old_box.min_z + 0.01,
            f64::from(pos.x) + 0.6,
            1.8,
            actual_box.min_z - 0.01,
        );
        assert!(body.intersects(&old_box));
        assert!(!body.intersects(&actual_box));

        let mut state = |p: BlockPos| if p == pos { pointed } else { 0 };
        assert!(!CollisionContext::default().intersects_blocks(body, &mut state));
        let delta = Vec3::new(0.5, 0.0, 0.0);
        let moved = CollisionContext::default().resolve(body, delta, 0.6, true, |p| {
            if p == pos { pointed } else { 0 }
        });
        assert_eq!(moved.delta, delta);
        assert!(!moved.horizontal_collision);
    }

    #[test]
    fn negative_sweep_stops_at_nearest_block_across_chunk_boundary() {
        let body = Aabb::new(-14.8, 0., 0.2, -14.2, 1., 0.8);
        let hit = resolve_aabb_movement(body, Vec3::new(-5., 0., 0.), |p| matches!(p.x, -19 | -17));
        assert!((hit.delta.x + 1.2).abs() < EPS);
    }
}
