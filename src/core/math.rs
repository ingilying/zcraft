//! Coordinate and geometry primitives (`BlockPos`, `ChunkPos`, `SectionPos`, `Direction`, `Vec3`, `Aabb`).

use serde::{Deserialize, Serialize};

/// Cardinal axis (`net.minecraft.core.Direction.Axis`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Axis {
    X,
    Y,
    Z,
}

/// 6-way block face direction (`net.minecraft.core.Direction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum Direction {
    Down = 0,
    Up = 1,
    North = 2,
    South = 3,
    West = 4,
    East = 5,
}

impl Direction {
    pub const ALL: [Direction; 6] = [
        Direction::Down,
        Direction::Up,
        Direction::North,
        Direction::South,
        Direction::West,
        Direction::East,
    ];

    pub const fn from_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Down),
            1 => Some(Self::Up),
            2 => Some(Self::North),
            3 => Some(Self::South),
            4 => Some(Self::West),
            5 => Some(Self::East),
            _ => None,
        }
    }

    pub const fn opposite(self) -> Self {
        match self {
            Self::Down => Self::Up,
            Self::Up => Self::Down,
            Self::North => Self::South,
            Self::South => Self::North,
            Self::West => Self::East,
            Self::East => Self::West,
        }
    }

    pub const fn axis(self) -> Axis {
        match self {
            Self::Down | Self::Up => Axis::Y,
            Self::North | Self::South => Axis::Z,
            Self::West | Self::East => Axis::X,
        }
    }

    pub const fn step(self) -> (i32, i32, i32) {
        match self {
            Self::Down => (0, -1, 0),
            Self::Up => (0, 1, 0),
            Self::North => (0, 0, -1),
            Self::South => (0, 0, 1),
            Self::West => (-1, 0, 0),
            Self::East => (1, 0, 0),
        }
    }
}

/// Integer block coordinates (`net.minecraft.core.BlockPos`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct BlockPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl BlockPos {
    pub const ZERO: Self = Self::new(0, 0, 0);

    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    /// Packs coordinates into the 64-bit Minecraft network encoding
    /// (26 bits X, 26 bits Z, 12 bits Y).
    pub const fn as_long(self) -> i64 {
        (((self.x as i64) & 0x3FF_FFFF) << 38)
            | (((self.z as i64) & 0x3FF_FFFF) << 12)
            | ((self.y as i64) & 0xFFF)
    }

    pub const fn from_long(packed: i64) -> Self {
        let x = (packed >> 38) as i32;
        let z = ((packed << 26) >> 38) as i32;
        let y = ((packed << 52) >> 52) as i32;
        Self { x, y, z }
    }

    pub const fn offset(self, dx: i32, dy: i32, dz: i32) -> Self {
        Self::new(self.x + dx, self.y + dy, self.z + dz)
    }

    pub const fn relative(self, dir: Direction) -> Self {
        let (dx, dy, dz) = dir.step();
        self.offset(dx, dy, dz)
    }

    pub const fn chunk_pos(self) -> ChunkPos {
        ChunkPos::new(self.x >> 4, self.z >> 4)
    }

    pub const fn section_pos(self) -> SectionPos {
        SectionPos::new(self.x >> 4, self.y >> 4, self.z >> 4)
    }

    /// Local coordinates `(0..16, 0..16, 0..16)` inside the containing 16x16x16 chunk section.
    pub const fn section_local(self) -> (u8, u8, u8) {
        (
            (self.x & 15) as u8,
            (self.y & 15) as u8,
            (self.z & 15) as u8,
        )
    }
}

/// 2D chunk coordinates (`net.minecraft.world.level.ChunkPos`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ChunkPos {
    pub x: i32,
    pub z: i32,
}

impl ChunkPos {
    pub const ZERO: Self = Self::new(0, 0);

    pub const fn new(x: i32, z: i32) -> Self {
        Self { x, z }
    }

    pub const fn as_long(self) -> i64 {
        ((self.x as i64) & 0xFFFF_FFFF) | (((self.z as i64) & 0xFFFF_FFFF) << 32)
    }

    pub const fn from_long(packed: i64) -> Self {
        Self::new(packed as i32, (packed >> 32) as i32)
    }

    /// Anvil region coordinates (`r.<rx>.<rz>.mca`).
    pub const fn region_coords(self) -> (i32, i32) {
        (self.x >> 5, self.z >> 5)
    }

    /// Local chunk coordinates (`0..32, 0..32`) inside an Anvil region file.
    pub const fn region_local(self) -> (u8, u8) {
        ((self.x & 31) as u8, (self.z & 31) as u8)
    }
}

/// 3D 16x16x16 chunk section coordinates (`net.minecraft.core.SectionPos`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct SectionPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl SectionPos {
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    /// Packs section coordinates into Minecraft's 64-bit encoding (22 bits X, 22 bits Z, 20 bits Y).
    pub const fn as_long(self) -> i64 {
        (((self.x as i64) & 0x3F_FFFF) << 42)
            | (((self.z as i64) & 0x3F_FFFF) << 20)
            | ((self.y as i64) & 0xF_FFFF)
    }

    pub const fn from_long(packed: i64) -> Self {
        let x = (packed >> 42) as i32;
        let z = ((packed << 22) >> 42) as i32;
        let y = ((packed << 44) >> 44) as i32;
        Self { x, y, z }
    }
}

/// 3D double-precision position/velocity vector (`net.minecraft.world.phys.Vec3`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const ZERO: Self = Self::new(0.0, 0.0, 0.0);

    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    pub fn length_squared(self) -> f64 {
        self.x * self.x + self.y * self.y + self.z * self.z
    }

    pub fn distance_squared(self, other: Self) -> f64 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        dx * dx + dy * dy + dz * dz
    }

    pub fn block_pos(self) -> BlockPos {
        BlockPos::new(
            self.x.floor() as i32,
            self.y.floor() as i32,
            self.z.floor() as i32,
        )
    }
}

/// Axis-aligned bounding box (`net.minecraft.world.phys.AABB`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Aabb {
    pub min_x: f64,
    pub min_y: f64,
    pub min_z: f64,
    pub max_x: f64,
    pub max_y: f64,
    pub max_z: f64,
}

impl Aabb {
    pub fn new(x1: f64, y1: f64, z1: f64, x2: f64, y2: f64, z2: f64) -> Self {
        Self {
            min_x: x1.min(x2),
            min_y: y1.min(y2),
            min_z: z1.min(z2),
            max_x: x1.max(x2),
            max_y: y1.max(y2),
            max_z: z1.max(z2),
        }
    }

    pub fn intersects(&self, other: &Self) -> bool {
        self.min_x < other.max_x
            && self.max_x > other.min_x
            && self.min_y < other.max_y
            && self.max_y > other.min_y
            && self.min_z < other.max_z
            && self.max_z > other.min_z
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_pos_roundtrip() {
        for pos in [
            BlockPos::new(0, 0, 0),
            BlockPos::new(12345, 64, -98765),
            BlockPos::new(-33_554_432, -64, 33_554_431),
        ] {
            assert_eq!(BlockPos::from_long(pos.as_long()), pos);
        }
    }

    #[test]
    fn section_pos_roundtrip() {
        for pos in [
            SectionPos::new(0, 0, 0),
            SectionPos::new(-123, -4, 456),
            SectionPos::new(2_097_151, 524_287, -2_097_152),
        ] {
            assert_eq!(SectionPos::from_long(pos.as_long()), pos);
        }
    }

    #[test]
    fn chunk_pos_roundtrip_and_region() {
        let cp = ChunkPos::new(-33, 35);
        assert_eq!(ChunkPos::from_long(cp.as_long()), cp);
        assert_eq!(cp.region_coords(), (-2, 1));
        assert_eq!(cp.region_local(), (31, 3));
    }
}
