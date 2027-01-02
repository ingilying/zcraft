//! Context-aware block placement state resolution and placement validation
//! (`BlockPlaceContext`, `BlockItem.canPlace`, `BlockBehaviour.{canBeReplaced, canSurvive}`).

use crate::core::{Aabb, BlockPos, BlockStateTable, Direction, GameRegistries, TagRegistry};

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
    /// True when the clicked block itself is replaceable (air/water/grass).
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

    // Face-attached blocks (buttons, levers): floor / ceiling / wall.
    if prop_value(&default_props, "face").is_some() {
        let face = match ctx.clicked_face {
            Direction::Up => "floor",
            Direction::Down => "ceiling",
            _ => "wall",
        };
        props.push(("face".to_owned(), face.to_owned()));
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

    // Slabs and stairs use the clicked face first and the hit height for horizontal faces.
    let top_half = ctx.clicked_face == Direction::Down
        || (is_horizontal(ctx.clicked_face) && ctx.click_y > 0.5);
    if prop_value(&default_props, "half").is_some() && !ctx.block_name.ends_with("_door") {
        let top = if ctx.block_name.ends_with("_stairs") {
            top_half
        } else if ctx.replace_clicked {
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
        } else if top_half {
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

    // Pointed dripstone: vertical direction from clicked face, then thickness from neighbors.
    if ctx.block_name == "minecraft:pointed_dripstone"
        && prop_value(&default_props, "vertical_direction").is_some()
    {
        let neighbor = |dir: Direction| -> u32 {
            ctx.neighbor_states
                .iter()
                .find(|(d, _)| *d == dir)
                .map(|(_, s)| *s)
                .unwrap_or(0)
        };
        let default_dir = if ctx.clicked_face == Direction::Up {
            Direction::Up
        } else {
            Direction::Down
        };
        let valid = |dir: Direction| -> bool {
            let behind = neighbor(dir.opposite());
            is_sturdy_support(behind) || is_pointed_with_direction(behind, dir)
        };
        let tip_direction = if valid(default_dir) {
            default_dir
        } else if valid(default_dir.opposite()) {
            default_dir.opposite()
        } else {
            default_dir
        };
        let thickness = pointed_thickness_from_neighbors(tip_direction, true, neighbor);
        props.push((
            "vertical_direction".to_owned(),
            direction_to_vertical_str(tip_direction).to_owned(),
        ));
        props.push(("thickness".to_owned(), thickness.to_owned()));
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

fn is_horizontal(face: Direction) -> bool {
    matches!(
        face,
        Direction::North | Direction::South | Direction::East | Direction::West
    )
}

/// Checks whether clicking/targeting `existing_state` with `placing_block_name` merges into a
/// double slab (`SlabBlock.canBeReplaced` in Paper/Vanilla).
pub fn is_slab_merge(
    existing_state: u32,
    placing_block_name: &str,
    clicked_face: Direction,
    click_y: f32,
    replacing_clicked: bool,
) -> bool {
    if !placing_block_name.ends_with("_slab") || existing_state == 0 {
        return false;
    }
    let Some(existing_name) = GameRegistries::global().block_name_from_state(existing_state) else {
        return false;
    };
    if existing_name != placing_block_name {
        return false;
    }
    let props = BlockStateTable::global().properties(existing_state);
    let slab_type = prop_value(&props, "type").unwrap_or("bottom");
    if slab_type == "double" {
        return false;
    }
    if replacing_clicked {
        let above = click_y > 0.5;
        if slab_type == "bottom" {
            clicked_face == Direction::Up || (above && is_horizontal(clicked_face))
        } else {
            clicked_face == Direction::Down || (!above && is_horizontal(clicked_face))
        }
    } else {
        true
    }
}

/// Returns `true` if `existing_state` can be replaced when placing `placing_block_name`
/// (`BlockBehaviour.canBeReplaced`, `SlabBlock.canBeReplaced`, `SnowLayerBlock.canBeReplaced`).
pub fn can_be_replaced(
    existing_state: u32,
    placing_block_name: &str,
    clicked_face: Direction,
    click_y: f32,
    replacing_clicked: bool,
) -> bool {
    if existing_state == 0 {
        return true;
    }
    let Some(existing_name) = GameRegistries::global().block_name_from_state(existing_state) else {
        return true;
    };
    if matches!(
        existing_name.as_str(),
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    ) {
        return true;
    }

    // Slab merging into a double slab.
    if is_slab_merge(
        existing_state,
        placing_block_name,
        clicked_face,
        click_y,
        replacing_clicked,
    ) {
        return true;
    }

    // Snow layers (`SnowLayerBlock.canBeReplaced`):
    // 1-layer snow is replaceable by any other block; <8 layers is replaceable by snow itself.
    if existing_name == "minecraft:snow" {
        let props = BlockStateTable::global().properties(existing_state);
        let layers = prop_value(&props, "layers")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(1);
        if placing_block_name == "minecraft:snow" && layers < 8 {
            return !replacing_clicked || clicked_face == Direction::Up;
        }
        return layers == 1;
    }

    // Fluids (`water`, `lava`) are always replaceable (including by buckets/other blocks).
    if matches!(existing_name.as_str(), "minecraft:water" | "minecraft:lava") {
        return true;
    }

    // Vanilla `#minecraft:replaceable` tag (`BlockBehaviour.canBeReplaced`):
    // replaceable unless holding the exact same block item.
    if TagRegistry::global().has_block_tag("minecraft:replaceable", &existing_name) {
        return placing_block_name.is_empty() || placing_block_name != existing_name;
    }

    false
}

/// Returns `true` if `existing_state` can be replaced by a multi-block companion (door upper half,
/// bed head).
pub fn is_replaceable_for_companion(existing_state: u32) -> bool {
    can_be_replaced(existing_state, "", Direction::Up, 0.5, false)
}

/// Resolves wall-mounted variant for `StandingAndWallBlockItem` blocks (e.g. torches) when placed
/// against a horizontal face. Returns `(wall_block_name, wall_state_id)`.
pub fn wall_variant_for_face(
    block_name: &str,
    clicked_face: Direction,
) -> Option<(&'static str, u32)> {
    let facing = horizontal_face(clicked_face)?;
    let wall_name = match block_name {
        "minecraft:torch" => "minecraft:wall_torch",
        "minecraft:soul_torch" => "minecraft:soul_wall_torch",
        "minecraft:redstone_torch" => "minecraft:redstone_wall_torch",
        _ => return None,
    };
    let state = BlockStateTable::global()
        .state_id(wall_name, &[("facing".to_owned(), facing.to_owned())])?;
    Some((wall_name, state))
}

/// Returns `true` if `block_name` has an empty collision shape (`!hasCollision` in Paper/Vanilla).
fn has_empty_collision(block_name: &str, state_id: u32) -> bool {
    if state_id == 0 {
        return true;
    }
    if matches!(
        block_name,
        "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:water"
            | "minecraft:lava"
            | "minecraft:bubble_column"
            | "minecraft:powder_snow"
            | "minecraft:fire"
            | "minecraft:soul_fire"
            | "minecraft:nether_portal"
            | "minecraft:end_portal"
            | "minecraft:cobweb"
            | "minecraft:scaffolding"
            | "minecraft:lever"
            | "minecraft:redstone_wire"
            | "minecraft:tripwire"
            | "minecraft:tripwire_hook"
            | "minecraft:sugar_cane"
            | "minecraft:sweet_berry_bush"
            | "minecraft:brown_mushroom"
            | "minecraft:red_mushroom"
            | "minecraft:crimson_fungus"
            | "minecraft:warped_fungus"
            | "minecraft:nether_wart"
            | "minecraft:kelp"
            | "minecraft:kelp_plant"
            | "minecraft:twisting_vines"
            | "minecraft:twisting_vines_plant"
            | "minecraft:weeping_vines"
            | "minecraft:weeping_vines_plant"
            | "minecraft:cave_vines"
            | "minecraft:cave_vines_plant"
            | "minecraft:bamboo_sapling"
            | "minecraft:structure_void"
            | "minecraft:light"
            | "minecraft:torch"
            | "minecraft:wall_torch"
            | "minecraft:soul_torch"
            | "minecraft:soul_wall_torch"
            | "minecraft:redstone_torch"
            | "minecraft:redstone_wall_torch"
    ) {
        return true;
    }
    if block_name == "minecraft:snow" {
        let props = BlockStateTable::global().properties(state_id);
        let layers = prop_value(&props, "layers")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(1);
        return layers <= 1;
    }
    if block_name.ends_with("_sign")
        || block_name.ends_with("_banner")
        || block_name.ends_with("_button")
        || block_name.ends_with("_pressure_plate")
        || block_name.ends_with("_rail")
        || block_name == "minecraft:rail"
    {
        return true;
    }
    let tags = TagRegistry::global();
    if tags.has_block_tag("minecraft:replaceable", block_name)
        || tags.has_block_tag("minecraft:saplings", block_name)
        || tags.has_block_tag("minecraft:crops", block_name)
        || tags.has_block_tag("minecraft:rails", block_name)
        || tags.has_block_tag("minecraft:buttons", block_name)
        || tags.has_block_tag("minecraft:pressure_plates", block_name)
        || tags.has_block_tag("minecraft:banners", block_name)
        || tags.has_block_tag("minecraft:all_signs", block_name)
    {
        return true;
    }
    if tags.has_block_tag("minecraft:flowers", block_name)
        && !block_name.ends_with("_leaves")
        && block_name != "minecraft:chorus_flower"
    {
        return true;
    }
    false
}

fn direction_to_vertical_str(direction: Direction) -> &'static str {
    match direction {
        Direction::Up => "up",
        _ => "down",
    }
}

fn pointed_thickness(state_id: u32) -> Option<&'static str> {
    match state_id {
        0 => None,
        _ => {
            let name = GameRegistries::global().block_name_from_state(state_id)?;
            if name != "minecraft:pointed_dripstone" {
                return None;
            }
            let props = BlockStateTable::global().properties(state_id);
            match prop_value(&props, "thickness") {
                Some("tip") => Some("tip"),
                Some("tip_merge") => Some("tip_merge"),
                Some("frustum") => Some("frustum"),
                Some("middle") => Some("middle"),
                Some("base") => Some("base"),
                _ => None,
            }
        }
    }
}

/// Returns the `vertical_direction` of a pointed dripstone state (`Up` = stalagmite,
/// `Down` = stalactite), or `None` for any other block.
pub fn pointed_dripstone_direction(state_id: u32) -> Option<Direction> {
    if state_id == 0 {
        return None;
    }
    let name = GameRegistries::global().block_name_from_state(state_id)?;
    if name != "minecraft:pointed_dripstone" {
        return None;
    }
    let props = BlockStateTable::global().properties(state_id);
    match prop_value(&props, "vertical_direction") {
        Some("up") => Some(Direction::Up),
        Some("down") => Some(Direction::Down),
        _ => None,
    }
}

/// Returns the pointed dripstone `thickness` property string.
pub fn pointed_dripstone_thickness(state_id: u32) -> Option<&'static str> {
    pointed_thickness(state_id)
}

fn is_pointed_with_direction(state_id: u32, direction: Direction) -> bool {
    pointed_dripstone_direction(state_id) == Some(direction)
        && pointed_thickness(state_id).is_some()
}

fn pointed_thickness_from_neighbors<F>(
    tip_direction: Direction,
    merge_opposing_tips: bool,
    mut neighbor: F,
) -> &'static str
where
    F: FnMut(Direction) -> u32,
{
    let base_direction = tip_direction.opposite();
    let in_front = neighbor(tip_direction);
    if is_pointed_with_direction(in_front, base_direction) {
        return if !merge_opposing_tips && pointed_thickness(in_front) != Some("tip_merge") {
            "tip"
        } else {
            "tip_merge"
        };
    }
    if !is_pointed_with_direction(in_front, tip_direction) {
        return "tip";
    }
    let in_front_thickness = pointed_thickness(in_front).unwrap_or("tip");
    if in_front_thickness != "tip" && in_front_thickness != "tip_merge" {
        let behind = neighbor(base_direction);
        if !is_pointed_with_direction(behind, tip_direction) {
            "base"
        } else {
            "middle"
        }
    } else {
        "frustum"
    }
}

/// Paper `SpeleothemBlock.calculateSpeleothemThickness` at `pos`.
pub fn pointed_dripstone_thickness_for<F>(
    pos: BlockPos,
    tip_direction: Direction,
    merge_opposing_tips: bool,
    mut get_block: F,
) -> &'static str
where
    F: FnMut(BlockPos) -> u32,
{
    pointed_thickness_from_neighbors(tip_direction, merge_opposing_tips, |dir| {
        get_block(pos.relative(dir))
    })
}

/// Resolves a pointed dripstone state with the given properties.
pub fn pointed_dripstone_state(
    tip_direction: Direction,
    thickness: &str,
    waterlogged: bool,
) -> Option<u32> {
    BlockStateTable::global().state_id(
        "minecraft:pointed_dripstone",
        &[
            (
                "vertical_direction".to_owned(),
                direction_to_vertical_str(tip_direction).to_owned(),
            ),
            ("thickness".to_owned(), thickness.to_owned()),
            ("waterlogged".to_owned(), waterlogged.to_string()),
        ],
    )
}

/// Paper `SpeleothemBlock.isValidSpeleothemPlacement`: sturdy face behind the tip direction, or
/// an adjacent pointed dripstone with the same tip direction.
pub fn pointed_dripstone_valid_placement<F>(
    pos: BlockPos,
    tip_direction: Direction,
    mut get_block: F,
) -> bool
where
    F: FnMut(BlockPos) -> u32,
{
    let behind = get_block(pos.relative(tip_direction.opposite()));
    is_sturdy_support(behind) || is_pointed_with_direction(behind, tip_direction)
}

/// Returns the world-space collision AABB of `block_name` (`state_id`) at `pos`, or `None` if the
/// block has an empty collision shape (`BlockStateBase.getCollisionShape` in Paper/Vanilla).
pub fn block_collision_aabb(_block_name: &str, state_id: u32, pos: BlockPos) -> Option<Aabb> {
    let table = crate::world::BlockCollisionTable::global();
    let boxes = table.boxes(state_id);
    let mut iter = boxes.iter().map(|&b| table.world_box_at(state_id, b, pos));
    let first = iter.next()?;
    let mut min_x = first.min_x;
    let mut min_y = first.min_y;
    let mut min_z = first.min_z;
    let mut max_x = first.max_x;
    let mut max_y = first.max_y;
    let mut max_z = first.max_z;
    for b in iter {
        min_x = min_x.min(b.min_x);
        min_y = min_y.min(b.min_y);
        min_z = min_z.min(b.min_z);
        max_x = max_x.max(b.max_x);
        max_y = max_y.max(b.max_y);
        max_z = max_z.max(b.max_z);
    }
    Some(Aabb::new(min_x, min_y, min_z, max_x, max_y, max_z))
}

/// Strict AABB overlap check matching Paper's `Shapes.joinIsNotEmpty(..., BooleanOp.AND)` with
/// `Shapes.EPSILON = 1e-7` (touching faces do NOT count as intersecting).
pub fn aabbs_intersect_strict(a: Aabb, b: Aabb) -> bool {
    const EPS: f64 = 1e-7;
    a.max_x > b.min_x + EPS
        && a.min_x < b.max_x - EPS
        && a.max_y > b.min_y + EPS
        && a.min_y < b.max_y - EPS
        && a.max_z > b.min_z + EPS
        && a.min_z < b.max_z - EPS
}

/// Returns `true` if `state_id` represents a non-air, non-replaceable colliding block capable of
/// supporting attached/floor blocks (`isFaceSturdy` approximation).
pub fn is_sturdy_support(state_id: u32) -> bool {
    if state_id == 0 {
        return false;
    }
    let Some(name) = GameRegistries::global().block_name_from_state(state_id) else {
        return false;
    };
    !has_empty_collision(&name, state_id)
}

fn is_non_empty_block(state_id: u32) -> bool {
    if state_id == 0 {
        return false;
    }
    let Some(name) = GameRegistries::global().block_name_from_state(state_id) else {
        return false;
    };
    !matches!(
        name.as_str(),
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    )
}

fn dir_from_facing_str(facing: &str) -> Option<Direction> {
    match facing {
        "north" => Some(Direction::North),
        "south" => Some(Direction::South),
        "east" => Some(Direction::East),
        "west" => Some(Direction::West),
        "up" => Some(Direction::Up),
        "down" => Some(Direction::Down),
        _ => None,
    }
}

fn is_dirt_like(name: &str) -> bool {
    TagRegistry::global().has_block_tag("minecraft:dirt", name)
        || matches!(
            name,
            "minecraft:grass_block"
                | "minecraft:podzol"
                | "minecraft:mycelium"
                | "minecraft:farmland"
                | "minecraft:moss_block"
                | "minecraft:mud"
                | "minecraft:muddy_mangrove_roots"
                | "minecraft:pale_moss_block"
        )
}

/// Validates whether `block_name` (`state_id`) can survive at `target` (`BlockStateBase.canSurvive`
/// in Paper/Vanilla).
pub fn can_survive<F>(block_name: &str, state_id: u32, target: BlockPos, mut get_block: F) -> bool
where
    F: FnMut(BlockPos) -> u32,
{
    let below_pos = target.offset(0, -1, 0);
    if block_name == "minecraft:frogspawn" {
        return crate::entity::physics::is_water(get_block(below_pos));
    }

    if block_name == "minecraft:pointed_dripstone" {
        let Some(tip_direction) = pointed_dripstone_direction(state_id) else {
            return false;
        };
        return pointed_dripstone_valid_placement(target, tip_direction, &mut get_block);
    }

    // Wall-mounted torches, signs, banners, ladders, tripwire hooks: need sturdy block behind facing.
    if matches!(
        block_name,
        "minecraft:wall_torch"
            | "minecraft:soul_wall_torch"
            | "minecraft:redstone_wall_torch"
            | "minecraft:ladder"
            | "minecraft:tripwire_hook"
    ) || block_name.ends_with("_wall_sign")
        || block_name.ends_with("_wall_banner")
    {
        let props = BlockStateTable::global().properties(state_id);
        let facing = prop_value(&props, "facing")
            .and_then(dir_from_facing_str)
            .unwrap_or(Direction::North);
        let support_pos = target.relative(facing.opposite());
        return is_sturdy_support(get_block(support_pos));
    }

    // Face-attached blocks (buttons, levers): check floor/ceiling/wall support.
    if block_name == "minecraft:lever"
        || TagRegistry::global().has_block_tag("minecraft:buttons", block_name)
    {
        let props = BlockStateTable::global().properties(state_id);
        let face = prop_value(&props, "face").unwrap_or("wall");
        let support_pos = match face {
            "floor" => below_pos,
            "ceiling" => target.offset(0, 1, 0),
            _ => {
                let facing = prop_value(&props, "facing")
                    .and_then(dir_from_facing_str)
                    .unwrap_or(Direction::North);
                target.relative(facing.opposite())
            }
        };
        return is_sturdy_support(get_block(support_pos));
    }

    // Floor torches, doors, rails, pressure plates, redstone components, cakes, standing signs/banners.
    if matches!(
        block_name,
        "minecraft:torch"
            | "minecraft:soul_torch"
            | "minecraft:redstone_torch"
            | "minecraft:redstone_wire"
            | "minecraft:repeater"
            | "minecraft:comparator"
            | "minecraft:cake"
    ) || block_name.ends_with("_door")
        || TagRegistry::global().has_block_tag("minecraft:rails", block_name)
        || TagRegistry::global().has_block_tag("minecraft:pressure_plates", block_name)
        || (block_name.ends_with("_sign")
            && !block_name.contains("wall_")
            && !block_name.contains("hanging_"))
        || (block_name.ends_with("_banner") && !block_name.contains("wall_"))
    {
        return is_sturdy_support(get_block(below_pos));
    }

    // Carpets (`CarpetBlock.canSurvive`: `!level.isEmptyBlock(pos.below())`).
    if block_name.ends_with("_carpet") {
        return is_non_empty_block(get_block(below_pos));
    }

    // Snow layers (`SnowLayerBlock.canSurvive`).
    if block_name == "minecraft:snow" {
        let below = get_block(below_pos);
        let Some(name) = GameRegistries::global().block_name_static_from_state(below) else {
            return false;
        };
        let tags = TagRegistry::global();
        return !tags.has_block_tag("minecraft:cannot_support_snow_layer", name)
            && (tags.has_block_tag("minecraft:support_override_snow_layer", name)
                || crate::world::light::BlockLightTable::global().is_top_face_full(below)
                || (name == "minecraft:snow"
                    && BlockStateTable::global().has_property(below, "layers", "8")));
    }

    // Crops require farmland below.
    if TagRegistry::global().has_block_tag("minecraft:crops", block_name) {
        let below = get_block(below_pos);
        return GameRegistries::global()
            .block_name_from_state(below)
            .as_deref()
            == Some("minecraft:farmland");
    }

    // Saplings, flowers, grass, ferns require dirt-like soil.
    let tags = TagRegistry::global();
    if tags.has_block_tag("minecraft:saplings", block_name)
        || matches!(
            block_name,
            "minecraft:short_grass"
                | "minecraft:tall_grass"
                | "minecraft:fern"
                | "minecraft:large_fern"
                | "minecraft:bush"
        )
        || (tags.has_block_tag("minecraft:flowers", block_name)
            && !block_name.ends_with("_leaves")
            && !matches!(
                block_name,
                "minecraft:chorus_flower" | "minecraft:cactus_flower" | "minecraft:spore_blossom"
            ))
    {
        let below = get_block(below_pos);
        return GameRegistries::global()
            .block_name_from_state(below)
            .is_some_and(|n| is_dirt_like(&n));
    }

    // Dead bush requires sand/dirt/terracotta.
    if block_name == "minecraft:dead_bush" {
        let below = get_block(below_pos);
        return GameRegistries::global()
            .block_name_from_state(below)
            .is_some_and(|n| {
                tags.has_block_tag("minecraft:sand", &n)
                    || is_dirt_like(&n)
                    || n == "minecraft:terracotta"
                    || n.ends_with("_terracotta")
            });
    }

    // Cactus requires sand or cactus below and no solid horizontal neighbors.
    if block_name == "minecraft:cactus" {
        let below = get_block(below_pos);
        let valid_base = GameRegistries::global()
            .block_name_from_state(below)
            .is_some_and(|n| n == "minecraft:cactus" || tags.has_block_tag("minecraft:sand", &n));
        if !valid_base {
            return false;
        }
        for dir in [
            Direction::North,
            Direction::South,
            Direction::East,
            Direction::West,
        ] {
            let nb = get_block(target.relative(dir));
            if is_sturdy_support(nb)
                || GameRegistries::global()
                    .block_name_from_state(nb)
                    .as_deref()
                    == Some("minecraft:lava")
            {
                return false;
            }
        }
        return true;
    }

    // Sugar cane requires sugar cane below or (dirt/sand below + water adjacent to below).
    if block_name == "minecraft:sugar_cane" {
        let below = get_block(below_pos);
        let Some(below_name) = GameRegistries::global().block_name_from_state(below) else {
            return false;
        };
        if below_name == "minecraft:sugar_cane" {
            return true;
        }
        if !is_dirt_like(&below_name) && !tags.has_block_tag("minecraft:sand", &below_name) {
            return false;
        }
        for dir in [
            Direction::North,
            Direction::South,
            Direction::East,
            Direction::West,
        ] {
            let nb = get_block(below_pos.relative(dir));
            if GameRegistries::global()
                .block_name_from_state(nb)
                .as_deref()
                .is_some_and(|n| matches!(n, "minecraft:water" | "minecraft:frosted_ice"))
            {
                return true;
            }
        }
        return false;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(name: &str) -> u32 {
        GameRegistries::global().block_state_id(name).unwrap()
    }

    fn state_with(name: &str, props: &[(&str, &str)]) -> u32 {
        let owned: Vec<(String, String)> = props
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        BlockStateTable::global().state_id(name, &owned).unwrap()
    }

    #[test]
    fn can_be_replaced_matches_paper_rules() {
        let stone = state("minecraft:stone");
        let grass = state("minecraft:short_grass");
        let water = state("minecraft:water");
        let snow1 = state_with("minecraft:snow", &[("layers", "1")]);
        let snow2 = state_with("minecraft:snow", &[("layers", "2")]);
        let slab_bottom = state_with("minecraft:oak_slab", &[("type", "bottom")]);
        let slab_double = state_with("minecraft:oak_slab", &[("type", "double")]);

        assert!(can_be_replaced(
            0,
            "minecraft:stone",
            Direction::Up,
            0.5,
            true
        ));
        assert!(!can_be_replaced(
            stone,
            "minecraft:stone",
            Direction::Up,
            0.5,
            true
        ));
        assert!(!can_be_replaced(
            stone,
            "minecraft:stone",
            Direction::Up,
            0.5,
            false
        ));
        assert!(can_be_replaced(
            grass,
            "minecraft:stone",
            Direction::Up,
            0.5,
            true
        ));
        assert!(!can_be_replaced(
            grass,
            "minecraft:short_grass",
            Direction::Up,
            0.5,
            true
        ));
        assert!(can_be_replaced(
            water,
            "minecraft:stone",
            Direction::Up,
            0.5,
            false
        ));
        assert!(can_be_replaced(
            water,
            "minecraft:water",
            Direction::Up,
            0.5,
            false
        ));

        // Snow layers
        assert!(can_be_replaced(
            snow1,
            "minecraft:stone",
            Direction::Up,
            0.5,
            true
        ));
        assert!(!can_be_replaced(
            snow2,
            "minecraft:stone",
            Direction::Up,
            0.5,
            true
        ));
        assert!(can_be_replaced(
            snow2,
            "minecraft:snow",
            Direction::Up,
            0.5,
            true
        ));
        assert!(!can_be_replaced(
            snow2,
            "minecraft:snow",
            Direction::North,
            0.5,
            true
        ));

        // Slabs
        assert!(can_be_replaced(
            slab_bottom,
            "minecraft:oak_slab",
            Direction::Up,
            0.5,
            true
        ));
        assert!(can_be_replaced(
            slab_bottom,
            "minecraft:oak_slab",
            Direction::North,
            0.75,
            true
        ));
        assert!(!can_be_replaced(
            slab_bottom,
            "minecraft:oak_slab",
            Direction::Down,
            0.5,
            true
        ));
        assert!(!can_be_replaced(
            slab_bottom,
            "minecraft:oak_slab",
            Direction::North,
            0.25,
            true
        ));
        assert!(can_be_replaced(
            slab_bottom,
            "minecraft:oak_slab",
            Direction::Down,
            0.5,
            false
        ));
        assert!(!can_be_replaced(
            slab_double,
            "minecraft:oak_slab",
            Direction::Up,
            0.5,
            true
        ));
        assert!(!can_be_replaced(
            slab_bottom,
            "minecraft:stone",
            Direction::Up,
            0.5,
            true
        ));
    }

    #[test]
    fn collision_aabb_and_strict_overlap() {
        let pos = BlockPos::new(1, 10, 2);
        let stone = state("minecraft:stone");
        let torch = state("minecraft:torch");
        let slab_bottom = state_with("minecraft:oak_slab", &[("type", "bottom")]);

        assert!(block_collision_aabb("minecraft:torch", torch, pos).is_none());
        let stone_box = block_collision_aabb("minecraft:stone", stone, pos).unwrap();
        let slab_box = block_collision_aabb("minecraft:oak_slab", slab_bottom, pos).unwrap();
        assert!((slab_box.max_y - 10.5).abs() < 1e-9);

        // Player standing flush on top of stone_box (y = 11.0) does NOT intersect.
        let on_top = Aabb::new(1.2, 11.0, 2.2, 1.8, 12.8, 2.8);
        assert!(!aabbs_intersect_strict(stone_box, on_top));

        // Player standing inside stone_box (y = 10.0) DOES intersect.
        let inside = Aabb::new(1.2, 10.0, 2.2, 1.8, 11.8, 2.8);
        assert!(aabbs_intersect_strict(stone_box, inside));

        // Player standing at y = 10.5 on top of bottom slab does NOT intersect.
        let on_slab = Aabb::new(1.2, 10.5, 2.2, 1.8, 12.3, 2.8);
        assert!(!aabbs_intersect_strict(slab_box, on_slab));
    }

    #[test]
    fn can_survive_validates_support_blocks() {
        let target = BlockPos::new(0, 64, 0);
        let below = BlockPos::new(0, 63, 0);
        let stone = state("minecraft:stone");
        let dirt = state("minecraft:dirt");
        let farmland = state("minecraft:farmland");
        let sand = state("minecraft:sand");
        let water = state("minecraft:water");
        let torch = state("minecraft:torch");
        let door = state("minecraft:oak_door");
        let wheat = state("minecraft:wheat");
        let sapling = state("minecraft:oak_sapling");
        let cactus = state("minecraft:cactus");
        let cane = state("minecraft:sugar_cane");

        // Torch requires sturdy block below.
        assert!(!can_survive("minecraft:torch", torch, target, |_| 0));
        assert!(can_survive("minecraft:torch", torch, target, |p| {
            if p == below { stone } else { 0 }
        }));

        // Wall torch requires sturdy block behind facing.
        let (wall_name, wall_state) =
            wall_variant_for_face("minecraft:torch", Direction::East).unwrap();
        assert!(!can_survive(wall_name, wall_state, target, |_| 0));
        assert!(can_survive(wall_name, wall_state, target, |p| {
            if p == BlockPos::new(-1, 64, 0) {
                stone
            } else {
                0
            }
        }));

        // Door requires sturdy block below.
        assert!(!can_survive("minecraft:oak_door", door, target, |_| 0));
        assert!(can_survive("minecraft:oak_door", door, target, |p| {
            if p == below { stone } else { 0 }
        }));

        // Crops require farmland; saplings require dirt-like.
        assert!(!can_survive("minecraft:wheat", wheat, target, |p| {
            if p == below { dirt } else { 0 }
        }));
        assert!(can_survive("minecraft:wheat", wheat, target, |p| {
            if p == below { farmland } else { 0 }
        }));
        assert!(!can_survive(
            "minecraft:oak_sapling",
            sapling,
            target,
            |p| if p == below { stone } else { 0 }
        ));
        assert!(can_survive("minecraft:oak_sapling", sapling, target, |p| {
            if p == below { dirt } else { 0 }
        }));

        // Cactus requires sand below and no sturdy horizontal neighbor.
        assert!(can_survive("minecraft:cactus", cactus, target, |p| {
            if p == below { sand } else { 0 }
        }));
        assert!(!can_survive("minecraft:cactus", cactus, target, |p| {
            if p == below {
                sand
            } else if p == BlockPos::new(1, 64, 0) {
                stone
            } else {
                0
            }
        }));

        // Sugar cane requires water adjacent to soil.
        assert!(!can_survive("minecraft:sugar_cane", cane, target, |p| {
            if p == below { sand } else { 0 }
        }));
        assert!(can_survive("minecraft:sugar_cane", cane, target, |p| {
            if p == below {
                sand
            } else if p == BlockPos::new(1, 63, 0) {
                water
            } else {
                0
            }
        }));
    }
}
