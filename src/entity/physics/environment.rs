//! Shared contact and fall rules for server and client-driven movement.
use super::calculate_fall_damage;
use crate::core::{Aabb, BlockPos, BlockStateTable, Direction, GameRegistries};
use std::sync::OnceLock;

pub(crate) fn ground_friction(state: u32) -> f64 {
    match GameRegistries::global().block_name_static_from_state(state) {
        Some("minecraft:blue_ice") => 0.989,
        Some("minecraft:ice" | "minecraft:packed_ice" | "minecraft:frosted_ice") => 0.98,
        Some("minecraft:slime_block") => 0.8,
        _ => 0.6,
    }
}

pub(crate) fn track_fall(
    distance: &mut f64,
    dy: f64,
    grounded: bool,
    reset: bool,
    surface: &str,
) -> f32 {
    if reset || dy > 0. {
        *distance = 0.;
    } else {
        *distance -= dy;
    }
    if grounded {
        let fall = std::mem::take(distance);
        match surface {
            // SlimeBlock.fallOn never calls the ordinary damage path, including when crouched.
            "minecraft:slime_block" => 0.,
            "minecraft:honey_block" => super::scaled_fall_damage(fall, 0.2),
            _ => calculate_fall_damage(fall),
        }
    } else {
        0.
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Fluid {
    Water(f64),
    Lava(f64),
    Dry,
}
impl Fluid {
    pub(crate) fn water(self) -> bool {
        matches!(self, Self::Water(_))
    }
}

/// Fluid states are immutable for the pinned registry. Cache their level once,
/// including source water held by waterlogged blocks and aquatic plants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Liquid {
    Water,
    Lava,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FluidCell {
    pub kind: Liquid,
    pub level: u8,
    pub bubble_down: Option<bool>,
}

impl FluidCell {
    pub fn height(self) -> f64 {
        let amount = if self.level >= 8 { 8 } else { 8 - self.level };
        f64::from(amount) / 9.
    }
}

pub(crate) fn fluid_cell(state: u32) -> Option<FluidCell> {
    static CELLS: OnceLock<Vec<Option<FluidCell>>> = OnceLock::new();
    let cells = CELLS.get_or_init(|| {
        let regs = GameRegistries::global();
        let props = BlockStateTable::global();
        (0..regs.total_block_states())
            .map(|id| {
                let name = regs.block_name_static_from_state(id)?;
                let kind = match name {
                    "minecraft:lava" => Liquid::Lava,
                    "minecraft:water"
                    | "minecraft:bubble_column"
                    | "minecraft:kelp"
                    | "minecraft:kelp_plant"
                    | "minecraft:seagrass"
                    | "minecraft:tall_seagrass" => Liquid::Water,
                    _ if props.has_property(id, "waterlogged", "true") => Liquid::Water,
                    _ => return None,
                };
                let level = if matches!(name, "minecraft:water" | "minecraft:lava") {
                    props
                        .properties(id)
                        .iter()
                        .find(|(k, _)| k == "level")
                        .and_then(|(_, v)| v.parse().ok())
                        .unwrap_or(0)
                } else {
                    0
                };
                let bubble_down = (name == "minecraft:bubble_column")
                    .then(|| props.has_property(id, "drag", "true"));
                Some(FluidCell {
                    kind,
                    level,
                    bubble_down,
                })
            })
            .collect()
    });
    cells.get(state as usize).copied().flatten()
}

pub(crate) fn is_water(state: u32) -> bool {
    fluid_cell(state).is_some_and(|c| c.kind == Liquid::Water)
}

pub(crate) fn fluid_surface(cell: FluidCell, pos: BlockPos, above: u32) -> f64 {
    let covered = fluid_cell(above).is_some_and(|c| c.kind == cell.kind);
    f64::from(pos.y) + if covered { 1. } else { cell.height() }
}

pub(crate) fn eyes_in_water(
    eye_y: f64,
    pos: BlockPos,
    state: u32,
    above: impl FnOnce() -> u32,
) -> bool {
    let Some(cell) = fluid_cell(state).filter(|c| c.kind == Liquid::Water) else {
        return false;
    };
    let next = above();
    // FluidState.getHeightForCamera: a source below a full bottom face is 1.0.
    if cell.level == 0
        && crate::world::BlockCollisionTable::global().has_full_face(next, Direction::Down)
    {
        return eye_y >= f64::from(pos.y) && eye_y <= f64::from(pos.y) + 1.;
    }
    eye_y <= fluid_surface(cell, pos, next)
}

/// Same 0.001 inset as Entity.getFluidInteractionBox. A dry entity touching
/// a cell boundary must not get dragged by the column next to it.
pub(crate) fn fluid_positions(body: Aabb) -> impl Iterator<Item = BlockPos> {
    let range = |min: f64, max: f64| (min + 0.001).floor() as i32..(max - 0.001).ceil() as i32;
    let ys = range(body.min_y, body.max_y);
    let zs = range(body.min_z, body.max_z);
    range(body.min_x, body.max_x).flat_map(move |x| {
        let zs = zs.clone();
        ys.clone()
            .flat_map(move |y| zs.clone().map(move |z| BlockPos::new(x, y, z)))
    })
}

pub(crate) fn body_fluid(body: Aabb, mut block: impl FnMut(BlockPos) -> u32) -> Fluid {
    let mut water = 0.0_f64;
    let mut lava = 0.0_f64;
    for pos in fluid_positions(body) {
        let Some(cell) = fluid_cell(block(pos)) else {
            continue;
        };
        let depth = fluid_surface(cell, pos, block(pos.offset(0, 1, 0))) - body.min_y;
        match cell.kind {
            Liquid::Water => water = water.max(depth),
            Liquid::Lava => lava = lava.max(depth),
        }
    }
    if water >= 0.001 {
        Fluid::Water(water)
    } else if lava >= 0.001 {
        Fluid::Lava(lava)
    } else {
        Fluid::Dry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn contact_properties_match_paper() {
        let id = |name| GameRegistries::global().block_state_id(name).unwrap();
        assert_eq!(ground_friction(id("minecraft:ice")), 0.98);
        assert_eq!(ground_friction(id("minecraft:blue_ice")), 0.989);
        assert_eq!(ground_friction(id("minecraft:slime_block")), 0.8);
        assert_eq!(ground_friction(id("minecraft:stone")), 0.6);
        let sample = |y, state, above| {
            body_fluid(Aabb::new(0.5, y, 0., 1.2, y + 1.8, 1.), |p| {
                match (p.x, p.y) {
                    (1, -48) => state,
                    (1, -47) => above,
                    _ => 0,
                }
            })
        };
        let water = id("minecraft:water");
        assert!(sample(-47.5, water, 0).water());
        assert!(!sample(-47.01, water, 0).water());
        assert!(sample(-47.01, water, water).water());
        assert!(matches!(
            sample(-47.5, id("minecraft:lava"), 0),
            Fluid::Lava(_)
        ));
        assert_eq!(
            body_fluid(Aabb::new(0., 0., 0., 1., 1., 1.), |p| if p.x == 1 {
                water
            } else {
                0
            }),
            Fluid::Dry
        );
        let mut distance = 6.;
        assert_eq!(track_fall(&mut distance, -1., true, true, ""), 0.);
        assert_eq!(distance, 0.);
        assert_eq!(track_fall(&mut distance, -7., true, false, ""), 4.);
        assert_eq!(track_fall(&mut distance, 0., true, false, ""), 0.);
    }
}
