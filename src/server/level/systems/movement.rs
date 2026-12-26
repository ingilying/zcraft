//! Currents modify velocity before block collision. Player motion remains client-driven.
use super::super::world_sim::DimChunkCache;
use crate::core::{Aabb, BlockPos, GameRegistries, TagRegistry, Vec3};
use crate::entity::physics::{Liquid, fluid_cell, fluid_positions, fluid_surface};
use crate::entity::{
    ActivationState, Collider, EntityIdentity, EntityKind, EntityStore, Transform, Velocity,
};
use crate::world::{BlockCollisionTable, DIM_THE_NETHER};

fn unit(v: Vec3) -> Vec3 {
    let len = v.length_squared().sqrt();
    if len < 1e-8 {
        Vec3::ZERO
    } else {
        Vec3::new(v.x / len, v.y / len, v.z / len)
    }
}

fn blocks_flow(state: u32) -> bool {
    state != 0
        && GameRegistries::global()
            .block_name_static_from_state(state)
            .is_some_and(|name| {
                TagRegistry::global().has_block_tag("minecraft:blocks_fluid_flow", name)
            })
}

// FlowingFluid.getFlow compares the intrinsic heights, including a drop
// into a lower column through an unobstructed neighbouring cell.
fn current(
    pos: BlockPos,
    cell: crate::entity::physics::FluidCell,
    get: &mut impl FnMut(BlockPos) -> u32,
) -> Vec3 {
    let mut flow = Vec3::ZERO;
    let mut waterfall = false;
    for (x, z) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
        let p = pos.offset(x, 0, z);
        let state = get(p);
        let neighbour = fluid_cell(state);
        if cell.level >= 8 && !waterfall {
            let wall = |s| {
                BlockCollisionTable::global()
                    .boxes(s)
                    .contains(&[0., 0., 0., 1., 1., 1.])
                    && GameRegistries::global().block_name_static_from_state(s)
                        != Some("minecraft:ice")
            };
            waterfall = wall(state) || wall(get(p.offset(0, 1, 0)));
        }
        let gradient = match neighbour {
            Some(n) if n.kind == cell.kind => cell.height() - n.height(),
            None if !blocks_flow(state) => {
                let Some(n) = fluid_cell(get(p.offset(0, -1, 0))).filter(|n| n.kind == cell.kind)
                else {
                    continue;
                };
                cell.height() + 8. / 9. - n.height()
            }
            _ => continue,
        };
        flow.x += f64::from(x) * gradient;
        flow.z += f64::from(z) * gradient;
    }
    if waterfall {
        flow = unit(flow);
        flow.y = -6.;
    }
    unit(flow)
}

fn apply_currents(body: Aabb, vel: &mut Vec3, nether: bool, get: impl FnMut(BlockPos) -> u32) {
    apply_flow(body, vel, nether, true, get);
}

// ItemEntity refreshes currents after moving. Bubble columns are contact effects
// and must not be applied a second time during that refresh.
pub(in crate::server::level) fn apply_flow(
    body: Aabb,
    vel: &mut Vec3,
    nether: bool,
    include_columns: bool,
    mut get: impl FnMut(BlockPos) -> u32,
) {
    let mut water = Vec3::ZERO;
    let mut lava = Vec3::ZERO;
    let mut bubble = None;
    for pos in fluid_positions(body) {
        let Some(cell) = fluid_cell(get(pos)) else {
            continue;
        };
        let above = get(pos.offset(0, 1, 0));
        let depth = fluid_surface(cell, pos, above) - body.min_y;
        if depth < 0.001 {
            continue;
        }
        if include_columns && let Some(down) = cell.bubble_down {
            let open = fluid_cell(above).is_none()
                && BlockCollisionTable::global().boxes(above).is_empty();
            if bubble.is_none() || open {
                bubble = Some((down, open));
            }
        }
        let v = current(pos, cell, &mut get);
        let total = match cell.kind {
            Liquid::Water => &mut water,
            Liquid::Lava => &mut lava,
        };
        let weight = if depth < 0.4 { depth } else { 1. };
        total.x += v.x * weight;
        total.y += v.y * weight;
        total.z += v.z * weight;
    }
    for (flow, scale) in [
        (water, 0.014_f64),
        (lava, if nether { 0.007 } else { 0.007 / 3. }),
    ] {
        if flow.length_squared() < 1e-5 {
            continue;
        }
        let impulse = unit(flow);
        let scale = if vel.x.abs() < 0.003 && vel.z.abs() < 0.003 {
            scale.max(0.0045)
        } else {
            scale
        };
        vel.x += impulse.x * scale;
        vel.y += impulse.y * scale;
        vel.z += impulse.z * scale;
    }
    // Apply at most one column impulse per tick, even for tall entities.
    if let Some((down, open)) = bubble {
        vel.y = match (down, open) {
            (true, true) => (vel.y - 0.03).max(-0.9),
            (true, false) => (vel.y - 0.03).max(-0.3),
            (false, true) => (vel.y + 0.1).min(1.8),
            (false, false) => (vel.y + 0.06).min(0.7),
        };
    }
}

pub(in crate::server::level) fn push_by_fluids(
    entities: &mut EntityStore,
    mut chunk_cache: DimChunkCache<'_>,
) -> usize {
    let mut count = 0;
    for (ident, tf, col, vel, act) in entities.query_mut::<(
        &EntityIdentity,
        &Transform,
        &Collider,
        &mut Velocity,
        &ActivationState,
    )>() {
        if !act.active
            || !matches!(
                ident.kind,
                EntityKind::Item | EntityKind::Mob | EntityKind::Projectile
            )
        {
            continue;
        }
        count += 1;
        let cache = chunk_cache.for_dim(&ident.dimension);
        apply_currents(
            col.bounding_box(tf.position),
            &mut vel.0,
            ident.dimension == DIM_THE_NETHER,
            |p| cache.get_block(p),
        );
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::BlockStateTable;

    fn state(name: &str, key: &str, value: &str) -> u32 {
        BlockStateTable::global()
            .state_id(name, &[(key.into(), value.into())])
            .unwrap()
    }

    #[test]
    fn currents_weight_gradients_and_detect_a_drop_at_the_body_edge() {
        let water = state("minecraft:water", "level", "0");
        let east = state("minecraft:water", "level", "2");
        let south = state("minecraft:water", "level", "4");
        let body = Aabb::new(-0.5, 0., 0.25, 0.1, 0.25, 0.75);
        let mut v = Vec3::ZERO;
        apply_currents(body, &mut v, false, |p| match (p.x, p.y, p.z) {
            (0, 0, 0) => water,
            (1, 0, 0) => east,
            (0, 0, 1) => south,
            _ => 0,
        });
        assert!((v.length_squared().sqrt() - 0.014).abs() < 1e-9);
        assert!((v.z / v.x - 2.).abs() < 1e-9);
        for (barrier, want) in [
            (0, 0.014),
            (
                GameRegistries::global()
                    .block_state_id("minecraft:glass")
                    .unwrap(),
                0.,
            ),
        ] {
            let mut v = Vec3::ZERO;
            apply_currents(body, &mut v, false, |p| match (p.x, p.y, p.z) {
                (0, 0, 0) | (1, -1, 0) => water,
                (1, 0, 0) => barrier,
                _ => 0,
            });
            assert_eq!(v.x, want);
        }
    }

    #[test]
    fn lava_scale_and_waterfall_vertical_current() {
        let lava = state("minecraft:lava", "level", "0");
        let flowing = state("minecraft:lava", "level", "2");
        let body = Aabb::new(0.2, 0., 0.2, 0.8, 0.5, 0.8);
        for (nether, speed, want) in [
            (true, 0., 0.007),
            (false, 0., 0.0045),
            (false, 0.1, 0.007 / 3.),
        ] {
            let mut v = Vec3::new(speed, 0., 0.);
            apply_currents(body, &mut v, nether, |p| match (p.x, p.y, p.z) {
                (0, 0, 0) => lava,
                (1, 0, 0) => flowing,
                _ => 0,
            });
            assert!((v.x - speed - want).abs() < 1e-9);
        }
        let falling = state("minecraft:water", "level", "8");
        let stone = GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap();
        let mut v = Vec3::ZERO;
        apply_currents(body, &mut v, false, |p| match (p.x, p.y, p.z) {
            (0, 0, 0) => falling,
            (1, 0, 0) => stone,
            _ => 0,
        });
        assert_eq!(v.y, -0.014);
    }

    #[test]
    fn bubble_impulses_distinguish_covered_and_open_columns() {
        for (drag, covered, want) in [
            ("true", true, -0.03),
            ("false", true, 0.06),
            ("false", false, 0.1),
        ] {
            let bubble = state("minecraft:bubble_column", "drag", drag);
            let mut v = Vec3::ZERO;
            apply_currents(Aabb::new(0.2, 0., 0.2, 0.8, 1.8, 0.8), &mut v, false, |p| {
                if p.x == 0 && p.z == 0 && p.y <= if covered { 2 } else { 1 } {
                    bubble
                } else {
                    0
                }
            });
            assert_eq!(v.y, want);
        }
    }
}
