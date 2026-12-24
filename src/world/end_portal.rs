//! End portal frame states and the horizontal 12-frame pattern.

use crate::core::{BlockPos, BlockStateTable, Direction, GameRegistries};

pub const FRAME: &str = "minecraft:end_portal_frame";

pub fn frame_state(facing: Direction, eye: bool) -> Option<u32> {
    let facing = match facing {
        Direction::North => "north",
        Direction::South => "south",
        Direction::West => "west",
        Direction::East => "east",
        _ => return None,
    };
    BlockStateTable::global().state_id(
        FRAME,
        &[
            ("facing".to_owned(), facing.to_owned()),
            ("eye".to_owned(), eye.to_string()),
        ],
    )
}

pub fn fill_frame(state: u32) -> Option<u32> {
    if GameRegistries::global()
        .block_name_from_state(state)
        .as_deref()
        != Some(FRAME)
    {
        return None;
    }
    let table = BlockStateTable::global();
    let mut props = table.properties(state);
    let (_, eye) = props
        .iter_mut()
        .find(|(key, value)| key == "eye" && value == "false")?;
    *eye = "true".to_owned();
    table.state_id(FRAME, &props)
}

/// Frame positions measured from the northwest corner of the 3×3 interior.
pub fn frame_ring(interior: BlockPos) -> impl Iterator<Item = (BlockPos, Direction)> {
    (0..3).flat_map(move |offset| {
        [
            (interior.offset(offset, 0, -1), Direction::South),
            (interior.offset(offset, 0, 3), Direction::North),
            (interior.offset(-1, 0, offset), Direction::East),
            (interior.offset(3, 0, offset), Direction::West),
        ]
    })
}

/// Finds a complete ring that contains the newly filled frame.
pub fn match_ring(frame: BlockPos, mut block_at: impl FnMut(BlockPos) -> u32) -> Option<BlockPos> {
    let sides = [
        (Direction::South, 0, 1),
        (Direction::North, 0, -3),
        (Direction::East, 1, 0),
        (Direction::West, -3, 0),
    ];
    let state = block_at(frame);
    for (facing, dx, dz) in sides {
        if frame_state(facing, true) != Some(state) {
            continue;
        }
        for offset in 0..3 {
            let interior = if dx == 0 {
                frame.offset(-offset, 0, dz)
            } else {
                frame.offset(dx, 0, -offset)
            };
            if frame_ring(interior)
                .all(|(pos, inward)| frame_state(inward, true) == Some(block_at(pos)))
            {
                return Some(interior);
            }
        }
    }
    None
}
