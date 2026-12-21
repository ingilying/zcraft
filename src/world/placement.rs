//! Context-aware block placement state resolution (`BlockPlacementContext`, Step 8).

use crate::core::{BlockStateTable, Direction};

/// Inputs describing a block placement.
pub struct BlockPlacementContext<'a> {
    pub block_name: &'a str,
    pub default_state: u32,
    pub clicked_face: Direction,
    pub click_y: f32,
    pub player_yaw: f32,
    pub in_water: bool,
    /// True when placing a slab onto an existing matching slab to form a double slab.
    pub merge_double: bool,
    /// True when the clicked block itself is replaceable (air/water/grass), so click_y selects
    /// slab/stairs vertical half; otherwise the clicked face does.
    pub replace_clicked: bool,
    /// Existing target block state (0 = air) and horizontal neighbors for shape joining.
    pub target_state: u32,
    pub neighbor_states: &'a [(Direction, u32)],
}

fn look_direction(yaw: f32) -> &'static str {
    let yaw = ((yaw % 360.0) + 360.0) % 360.0;
    if yaw >= 315.0 || yaw < 45.0 {
        "south"
    } else if yaw < 135.0 {
        "west"
    } else if yaw < 225.0 {
        "north"
    } else {
        "east"
    }
}

fn opposite(dir: &str) -> &'static str {
    match dir {
        "north" => "south",
        "south" => "north",
        "east" => "west",
        "west" => "east",
        _ => "north",
    }
}

fn horizontal_face(face: Direction) -> Option<&'static str> {
    match face {
        Direction::North => Some("north"),
        Direction::South => Some("south"),
        Direction::West => Some("west"),
        Direction::East => Some("east"),
        _ => None,
    }
}

fn prop_value<'a>(props: &'a [(String, String)], key: &str) -> Option<&'a str> {
    props
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// Resolves the exact non-default `BlockState` ID for placing `ctx.block_name` in this context.
pub fn resolve_placement_state(ctx: &BlockPlacementContext<'_>) -> u32 {
    let table = BlockStateTable::global();
    let default_props = table.properties(ctx.default_state);
    let mut props: Vec<(String, String)> = Vec::new();

    // Axis-aligned blocks (logs, quartz pillars, basalt, ...).
    if prop_value(&default_props, "axis").is_some()
        && prop_value(&default_props, "facing").is_none()
    {
        let axis = match ctx.clicked_face {
            Direction::East | Direction::West => "x",
            Direction::North | Direction::South => "z",
            Direction::Up | Direction::Down => "y",
        };
        props.push(("axis".to_owned(), axis.to_owned()));
    }

    // Horizontal facing blocks.
    if let Some(default_facing) = prop_value(&default_props, "facing") {
        let look = look_direction(ctx.player_yaw);
        let is_stairs = ctx.block_name.contains("stairs")
            || ctx.block_name.ends_with("_door")
            || ctx.block_name.ends_with("_bed");
        let is_attached = ctx.block_name.contains("ladder")
            || ctx.block_name.contains("vine")
            || ctx.block_name.contains("torch")
            || ctx.block_name.contains("button")
            || ctx.block_name.contains("lever")
            || ctx.block_name.contains("sign");
        let facing = if ctx.block_name == "minecraft:hopper" {
            // Hoppers never face `up`; clicking top/bottom points `down`, horizontal faces attach
            // pointing into the clicked block (`opposite(clicked_face)`).
            match horizontal_face(ctx.clicked_face) {
                Some(face) => opposite(face),
                None => "down",
            }
        } else if is_attached {
            horizontal_face(ctx.clicked_face).unwrap_or(look)
        } else if is_stairs {
            look
        } else if matches!(default_facing, "up" | "down") {
            if ctx.clicked_face == Direction::Down {
                "down"
            } else {
                "up"
            }
        } else {
            opposite(look)
        };
        props.push(("facing".to_owned(), facing.to_owned()));
    }

    // Stairs half (top/bottom).
    if prop_value(&default_props, "half").is_some() && !ctx.block_name.ends_with("_door") {
        let top = if ctx.replace_clicked {
            ctx.click_y > 0.5
        } else {
            ctx.clicked_face == Direction::Down
        };
        props.push((
            "half".to_owned(),
            if top { "top" } else { "bottom" }.to_owned(),
        ));
    }

    // Slabs: bottom/top/double.
    if ctx.block_name.ends_with("_slab") && prop_value(&default_props, "type").is_some() {
        let value = if ctx.merge_double {
            "double"
        } else if if ctx.replace_clicked {
            ctx.click_y > 0.5
        } else {
            ctx.clicked_face == Direction::Down
        } {
            "top"
        } else {
            "bottom"
        };
        props.push(("type".to_owned(), value.to_owned()));
    }

    // Waterlogged blocks placed into water.
    if prop_value(&default_props, "waterlogged").is_some() && ctx.in_water {
        props.push(("waterlogged".to_owned(), "true".to_owned()));
    }

    // Stairs corner shape joining from adjacent stairs.
    if ctx.block_name.contains("stairs") && prop_value(&default_props, "shape").is_some() {
        let facing = props
            .iter()
            .find(|(k, _)| k == "facing")
            .map(|(_, v)| v.as_str())
            .unwrap_or("north");
        let mut shape = "straight";
        for (dir, state) in ctx.neighbor_states {
            if *state == 0 {
                continue;
            }
            let neighbor_props = table.properties(*state);
            if prop_value(&neighbor_props, "shape").is_none() {
                continue;
            }
            let neighbor_facing = prop_value(&neighbor_props, "facing").unwrap_or("north");
            let neighbor_half = prop_value(&neighbor_props, "half").unwrap_or("bottom");
            let our_half = props
                .iter()
                .find(|(k, _)| k == "half")
                .map(|(_, v)| v.as_str())
                .unwrap_or("bottom");
            if neighbor_half != our_half {
                continue;
            }
            let dir_name = match dir {
                Direction::North => "north",
                Direction::South => "south",
                Direction::East => "east",
                Direction::West => "west",
                _ => continue,
            };
            if neighbor_facing == facing && dir_name != facing && dir_name != opposite(facing) {
                shape = if *dir == Direction::North {
                    "outer_left"
                } else {
                    "outer_right"
                };
            }
        }
        props.push(("shape".to_owned(), shape.to_owned()));
    }

    table
        .state_id(ctx.block_name, &props)
        .unwrap_or(ctx.default_state)
}

/// Direction a door/bed companion block extends toward for `name` and player yaw.
pub fn companion_offset(
    name: &str,
    player_yaw: f32,
    clicked_face: Direction,
) -> Option<(i32, i32, i32)> {
    if name.ends_with("_door") {
        return Some((0, 1, 0));
    }
    if name.ends_with("_bed") {
        let look = look_direction(player_yaw);
        return Some(match look {
            "north" => (0, 0, -1),
            "south" => (0, 0, 1),
            "west" => (-1, 0, 0),
            _ => (1, 0, 0),
        });
    }
    let _ = clicked_face;
    None
}
