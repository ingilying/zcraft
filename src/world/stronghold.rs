//! Seeded stronghold ring placement and chunk-local stamping.

use std::collections::HashSet;
use std::path::Path;

use serde::Deserialize;

use crate::core::{BlockPos, ChunkPos, GameRegistries};

use super::chunk::Chunk;
use super::end_portal::{frame_ring, frame_state};
use super::jigsaw::BoundingBox;
use super::noise::{LegacyRandomSource, coord_hash};

const STRONGHOLD: &str = "minecraft:stronghold";

#[derive(Debug, Deserialize)]
struct StructureSet {
    placement: Rings,
}

#[derive(Debug, Clone, Deserialize)]
struct Rings {
    #[serde(rename = "type")]
    kind: String,
    count: i32,
    distance: i32,
    spread: i32,
    preferred_biomes: String,
}

#[derive(Debug, Clone)]
pub(super) struct StrongholdPlacement {
    rings: Rings,
    pub preferred_biomes: HashSet<u32>,
}

impl StrongholdPlacement {
    pub fn load(data: &Path) -> Option<Self> {
        let text =
            std::fs::read_to_string(data.join("minecraft/worldgen/structure_set/strongholds.json"))
                .ok()?;
        let StructureSet { placement: rings } = serde_json::from_str(&text).ok()?;
        if rings.kind != "minecraft:concentric_rings"
            || !(0..=4095).contains(&rings.count)
            || !(0..=1023).contains(&rings.distance)
            || !(1..=1023).contains(&rings.spread)
        {
            return None;
        }
        let tags = crate::core::TagRegistry::load_from_datapack(data);
        let tag = rings.preferred_biomes.strip_prefix('#')?;
        let preferred_biomes = tags
            .tag_members("worldgen/biome", tag)
            .or_else(|| crate::core::TagRegistry::global().tag_members("worldgen/biome", tag))?
            .iter()
            .filter_map(|name| GameRegistries::global().biome_id(name))
            .collect();
        Some(Self {
            rings,
            preferred_biomes,
        })
    }

    pub fn candidates(&self, seed: i64) -> Vec<(ChunkPos, LegacyRandomSource)> {
        let Rings {
            count,
            distance,
            mut spread,
            ..
        } = self.rings;
        let mut random = LegacyRandomSource::new(seed);
        let mut angle = random.next_f64() * std::f64::consts::TAU;
        let mut index_in_ring = 0;
        let mut ring = 0;
        (0..count)
            .map(|index| {
                let radius = f64::from(distance * (4 + ring * 6))
                    + (random.next_f64() - 0.5) * (f64::from(distance) * 2.5);
                let chunk = ChunkPos::new(
                    (angle.cos() * radius + 0.5).floor() as i32,
                    (angle.sin() * radius + 0.5).floor() as i32,
                );
                let biome_random = LegacyRandomSource::new(random.next_i64());
                angle += std::f64::consts::TAU / f64::from(spread);
                index_in_ring += 1;
                if index_in_ring == spread {
                    ring += 1;
                    index_in_ring = 0;
                    spread = (spread + 2 * spread / (ring + 1)).min(count - index);
                    angle += random.next_f64() * std::f64::consts::TAU;
                }
                (chunk, biome_random)
            })
            .collect()
    }

    pub fn positions(
        &self,
        seed: i64,
        snap: impl Fn(ChunkPos, &mut LegacyRandomSource) -> ChunkPos,
    ) -> Vec<ChunkPos> {
        self.candidates(seed)
            .into_iter()
            .map(|(chunk, mut biome_random)| snap(chunk, &mut biome_random))
            .collect()
    }
}

/// Compare the centers of the candidate chunks, then return the selected start's locate position.
pub(super) fn nearest(positions: &[ChunkPos], origin: BlockPos) -> Option<BlockPos> {
    let chunk = positions.iter().min_by_key(|chunk| {
        let dx = i64::from(chunk.x) * 16 + 8 - i64::from(origin.x);
        let dz = i64::from(chunk.z) * 16 + 8 - i64::from(origin.z);
        dx * dx + dz * dz
    })?;
    Some(BlockPos::new(chunk.x * 16, 0, chunk.z * 16))
}

/// Assembles a connected underground ruin. Each part is evaluated in world coordinates
/// so chunk generation order does not affect doors, staircases, or portal frames.
pub(super) fn stamp(chunk: &mut Chunk, positions: &[ChunkPos], seed: i64) {
    let current = chunk.pos();
    for &start in positions {
        if (current.x - start.x).abs() > 3 || (current.z - start.z).abs() > 3 {
            continue;
        }
        stamp_start(chunk, start, seed);
    }
}

fn stamp_start(chunk: &mut Chunk, start: ChunkPos, seed: i64) {
    let mut random = LegacyRandomSource::new(coord_hash(seed, start.x, 0, start.z) as i64);
    let turns = random.next_u32_bounded(4);
    let length = 24 + random.next_u32_bounded(11) as i32;
    let floor = 12 + random.next_u32_bounded(20) as i32;
    let world = |x: i32, y: i32, z: i32| {
        let (x, z) = match turns {
            0 => (x, z),
            1 => (-z, x),
            2 => (-x, -z),
            _ => (z, -x),
        };
        BlockPos::new(start.x * 16 + 8 + x, floor + y, start.z * 16 + 8 + z)
    };
    let corners = [world(-13, 0, -6), world(13, 14, length + 12)];
    let bounds = BoundingBox::new(
        corners[0].x.min(corners[1].x),
        floor,
        corners[0].z.min(corners[1].z),
        corners[0].x.max(corners[1].x),
        floor + 14,
        corners[0].z.max(corners[1].z),
    );
    if !bounds.intersects(&BoundingBox::from_origin_and_size(
        BlockPos::new(chunk.pos().x * 16, floor, chunk.pos().z * 16),
        16,
        15,
        16,
    )) {
        return;
    }
    let regs = GameRegistries::global();
    let bricks = regs.block_state_id("minecraft:stone_bricks").unwrap_or(1);
    let cracked = regs
        .block_state_id("minecraft:cracked_stone_bricks")
        .unwrap_or(bricks);
    let mossy = regs
        .block_state_id("minecraft:mossy_stone_bricks")
        .unwrap_or(bricks);
    let air = regs.block_state_id("minecraft:cave_air").unwrap_or(0);
    let mut set = |pos: BlockPos, state| {
        if pos.chunk_pos() == chunk.pos() {
            let (x, _, z) = pos.section_local();
            if chunk
                .set_block(usize::from(x), pos.y, usize::from(z), state)
                .is_some()
                && chunk.block_entity(pos).is_some()
            {
                chunk.remove_block_entity(pos);
            }
        }
    };
    // First lay the shells of the archive, side chambers, passage, and portal hall.
    let rooms = [
        (-6, 8, -6, 6, 14, 5),
        (-13, 4, 9, 13, 10, 15),
        (-2, 0, length - 4, 2, 5, length),
        (-6, 0, length, 6, 7, length + 12),
    ];
    for (x0, y0, z0, x1, y1, z1) in rooms {
        for x in x0..=x1 {
            for y in y0..=y1 {
                for z in z0..=z1 {
                    let pos = world(x, y, z);
                    let wall = x == x0 || x == x1 || y == y0 || y == y1 || z == z0 || z == z1;
                    let state = if wall {
                        match coord_hash(seed, pos.x, pos.y, pos.z) % 10 {
                            0 => mossy,
                            1..=2 => cracked,
                            _ => bricks,
                        }
                    } else {
                        air
                    };
                    set(pos, state);
                }
            }
        }
    }
    let shelves = regs.block_state_id("minecraft:bookshelf").unwrap();
    for x in [-5, 5] {
        for z in -5..=4 {
            for y in 9..=12 {
                set(world(x, y, z), shelves);
            }
        }
    }
    // Both branches need a level landing at y=4 regardless of passage length.
    // Keep the outside walls intact at z=9 and z=15.
    let stairs = crate::core::BlockStateTable::global().with_property(
        regs.block_state_id("minecraft:stone_brick_stairs").unwrap(),
        "facing",
        ["north", "east", "south", "west"][turns as usize],
    );
    let height = |z: i32| {
        if z <= 9 {
            (13 - z).min(8)
        } else {
            (19 - z).clamp(0, 4)
        }
    };
    for z in 4..=length + 2 {
        let step = height(z);
        for x in -2i32..=2 {
            for y in step..=step + 4 {
                if x.abs() < 2 && y == step + 1 && height(z - 1) > step {
                    set(world(x, y, z), stairs);
                } else if x.abs() == 2 && (10..=14).contains(&z) && y > step {
                    set(world(x, y, z), air);
                } else if y == step || y == step + 4 || x.abs() == 2 {
                    set(world(x, y, z), bricks);
                } else {
                    set(world(x, y, z), air);
                }
            }
        }
    }
    // A raised dais lets players see and enter the ring from either side.
    for x in -2..=2 {
        for z in length + 5..=length + 9 {
            set(world(x, 1, z), bricks);
        }
    }
    let lava = regs.block_state_id("minecraft:lava").unwrap();
    for x in -1..=1 {
        for z in length + 6..=length + 8 {
            set(world(x, 1, z), lava);
        }
    }
    let a = world(-1, 2, length + 6);
    let b = world(1, 2, length + 8);
    let interior = BlockPos::new(a.x.min(b.x), a.y, a.z.min(b.z));
    let mut complete = true;
    for (pos, facing) in frame_ring(interior) {
        let eye = random.next_f32() > 0.9;
        complete &= eye;
        if let Some(state) = frame_state(facing, eye) {
            set(pos, state);
        }
    }
    if complete {
        let portal = regs.block_state_id("minecraft:end_portal").unwrap();
        for x in 0..3 {
            for z in 0..3 {
                set(interior.offset(x, 0, z), portal);
            }
        }
    }
    if chunk.pos() == start {
        chunk.set_structure_start(STRONGHOLD.to_owned(), bounds);
    }
    chunk.add_structure_reference(STRONGHOLD, start);
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet, VecDeque};

    use crate::core::Direction;

    use super::*;

    #[test]
    fn rooms_and_portal_are_independent_of_chunk_order_and_connected() {
        for (seed, start) in [(42, ChunkPos::new(1, -2)), (-42, ChunkPos::new(-2, 1))] {
            let positions: Vec<_> = (-3..=3)
                .flat_map(|z| (-3..=3).map(move |x| ChunkPos::new(start.x + x, start.z + z)))
                .collect();
            let generate = |order: Box<dyn Iterator<Item = ChunkPos>>| -> HashMap<_, _> {
                order
                    .map(|pos| {
                        let mut chunk = Chunk::new_empty(pos, 0, 4);
                        let stone = GameRegistries::global()
                            .block_state_id("minecraft:stone")
                            .unwrap();
                        for y in 8..48 {
                            for z in 0..16 {
                                for x in 0..16 {
                                    chunk.set_block(x, y, z, stone);
                                }
                            }
                        }
                        stamp(&mut chunk, &[start], seed);
                        (pos, chunk)
                    })
                    .collect()
            };
            let forward = generate(Box::new(positions.clone().into_iter()));
            let backward = generate(Box::new(positions.into_iter().rev()));
            let start_bounds = forward[&start].structure_starts()[STRONGHOLD];
            let get = |world: &HashMap<ChunkPos, Chunk>, pos: BlockPos| {
                let (x, _, z) = pos.section_local();
                world
                    .get(&pos.chunk_pos())
                    .map_or(0, |c| c.get_block(usize::from(x), pos.y, usize::from(z)))
            };
            let mut frames = Vec::new();
            let frame_id = GameRegistries::global()
                .block_state_id(super::super::end_portal::FRAME)
                .unwrap();
            let frame_name = GameRegistries::global().block_name_from_state(frame_id);
            for z in start_bounds.min_z..=start_bounds.max_z {
                for x in start_bounds.min_x..=start_bounds.max_x {
                    for y in start_bounds.min_y..=start_bounds.max_y {
                        let pos = BlockPos::new(x, y, z);
                        let a = get(&forward, pos);
                        assert_eq!(a, get(&backward, pos));
                        if GameRegistries::global().block_name_from_state(a) == frame_name {
                            frames.push(pos);
                        }
                    }
                }
            }
            assert_eq!(frames.len(), 12);
            let center = BlockPos::new(
                (frames.iter().map(|p| p.x).min().unwrap()
                    + frames.iter().map(|p| p.x).max().unwrap())
                    / 2,
                frames[0].y,
                (frames.iter().map(|p| p.z).min().unwrap()
                    + frames.iter().map(|p| p.z).max().unwrap())
                    / 2,
            );
            for (pos, direction) in frame_ring(center.offset(-1, 0, -1)) {
                let state = get(&forward, pos);
                assert!(
                    [frame_state(direction, false), frame_state(direction, true)]
                        .contains(&Some(state))
                );
            }
            let entry = BlockPos::new(start.x * 16 + 8, start_bounds.min_y + 9, start.z * 16 + 8);
            let air = GameRegistries::global()
                .block_state_id("minecraft:cave_air")
                .unwrap();
            let walkable = |p: BlockPos| {
                get(&forward, p) == air
                    && get(&forward, p.offset(0, 1, 0)) == air
                    && get(&forward, p.offset(0, -1, 0)) != air
            };
            assert!(walkable(entry));
            assert_eq!(
                GameRegistries::global()
                    .block_name_static_from_state(get(&forward, center.offset(0, -1, 0))),
                Some("minecraft:lava")
            );
            let mut seen = HashSet::from([entry]);
            let mut todo = VecDeque::from([entry]);
            while let Some(pos) = todo.pop_front() {
                for dir in [
                    Direction::North,
                    Direction::South,
                    Direction::East,
                    Direction::West,
                ] {
                    for dy in [-1, 0, 1] {
                        let next = pos.relative(dir).offset(0, dy, 0);
                        if walkable(next) && seen.insert(next) {
                            todo.push_back(next);
                        }
                    }
                }
            }
            assert!(seen.iter().any(|pos| pos.y == start_bounds.min_y + 5
                && ((pos.x - entry.x).abs() == 12 && (pos.z - entry.z).abs() == 12)));
            assert!(
                seen.iter().any(|pos| {
                    pos.y == center.y - 1
                        && (pos.x - center.x).abs() + (pos.z - center.z).abs() == 3
                }),
                "seed {seed}: stair and rooms must lead to the portal dais"
            );
        }
    }
}
