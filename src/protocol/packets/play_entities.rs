//! Player entity packets for Java 1.21.1 (protocol 767).
use crate::{
    game::ItemStack,
    protocol::{Encode, packets::play_blocks::put_item_stack, put_varint},
};
use std::io;
use uuid::Uuid;

// Official Minecraft Java 26.3 (protocol 777) entity registry IDs.
const PLAYER_ENTITY_TYPE: i32 = 159;
const ITEM_ENTITY_TYPE: i32 = 72;

/// Encode a 3D vector using Protocol 777's `LpVec3` low-precision wire format.
pub(crate) fn put_lp_vec3(velocity: [f64; 3], out: &mut Vec<u8>) {
    const ABS_MAX: f64 = 1.717_986_918_3e10;
    const ABS_MIN: f64 = 3.051_944_088_384_301e-5;
    let sanitize = |v: f64| {
        if v.is_nan() {
            0.0
        } else {
            v.clamp(-ABS_MAX, ABS_MAX)
        }
    };
    let [x, y, z] = velocity.map(sanitize);
    let max = x.abs().max(y.abs().max(z.abs()));
    if max < ABS_MIN {
        out.push(0);
        return;
    }
    let scale = max.ceil() as u64;
    let is_partial = (scale & 3) != scale;
    let markers = if is_partial { (scale & 3) | 4 } else { scale };
    let pack = |v: f64| ((v * 0.5 + 0.5) * 32766.0).round() as u64;
    let inv = scale as f64;
    let buf = markers | (pack(x / inv) << 3) | (pack(y / inv) << 18) | (pack(z / inv) << 33);
    out.push((buf & 0xff) as u8);
    out.push(((buf >> 8) & 0xff) as u8);
    out.extend_from_slice(&(((buf >> 16) & 0xffff_ffff) as u32).to_be_bytes());
    if is_partial {
        put_varint((scale >> 2) as i32, out);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityPose {
    // Store the wire bits for structural equality, not float equality.
    pub(crate) position: [u64; 3],
    pub yaw: u8,
    pub pitch: u8,
    // Preserve authoritative angles for selectors; wire angles are quantized.
    pub(crate) rotation: [u32; 2],
    pub on_ground: bool,
}

impl EntityPose {
    pub(crate) fn new(position: [f64; 3], yaw: f32, pitch: f32, on_ground: bool) -> Self {
        // Angles wrap at 360°, and floor matches the vanilla packed-angle rule.
        let angle = |value: f32| {
            (f64::from(value).rem_euclid(360.0) * (256.0 / 360.0)).floor() as u16 as u8
        };
        Self {
            position: position.map(f64::to_bits),
            yaw: angle(yaw),
            pitch: angle(pitch),
            rotation: [yaw.to_bits(), pitch.to_bits()],
            on_ground,
        }
    }

    fn encode_position(&self, out: &mut Vec<u8>) {
        for coordinate in self.position {
            out.extend_from_slice(&coordinate.to_be_bytes());
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct SpawnPlayer {
    pub id: i32,
    pub uuid: Uuid,
    pub pose: EntityPose,
}

impl Encode for SpawnPlayer {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.id, out);
        out.extend_from_slice(self.uuid.as_bytes());
        put_varint(PLAYER_ENTITY_TYPE, out);
        self.pose.encode_position(out);
        out.push(0); // LpVec3::ZERO
        out.extend_from_slice(&[self.pose.pitch, self.pose.yaw, self.pose.yaw]);
        put_varint(0, out); // data
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct RemovePlayerInfo(pub Vec<Uuid>);

impl Encode for RemovePlayerInfo {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.0.len().try_into().map_err(io::Error::other)?, out);
        for uuid in &self.0 {
            out.extend_from_slice(uuid.as_bytes());
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct RemoveEntities(pub Vec<i32>);

impl Encode for RemoveEntities {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.0.len().try_into().map_err(io::Error::other)?, out);
        for id in &self.0 {
            put_varint(*id, out);
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct EntityHeadRotation {
    pub id: i32,
    pub yaw: u8,
}

impl Encode for EntityHeadRotation {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.id, out);
        out.push(self.yaw);
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct EntityTeleport {
    pub id: i32,
    pub pose: EntityPose,
}

impl Encode for EntityTeleport {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.id, out);
        // PositionMoveRotation: position (3x f64), deltaMovement (3x f64), yaw (f32), pitch (f32)
        self.pose.encode_position(out);
        for _ in 0..3 {
            out.extend_from_slice(&0.0f64.to_be_bytes());
        }
        out.extend_from_slice(&self.pose.rotation[0].to_be_bytes());
        out.extend_from_slice(&self.pose.rotation[1].to_be_bytes());
        out.extend_from_slice(&0i32.to_be_bytes()); // Relative flags (0 = absolute)
        out.push(u8::from(self.pose.on_ground));
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct EntityLook {
    pub id: i32,
    pub pose: EntityPose,
}

impl Encode for EntityLook {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.id, out);
        out.extend_from_slice(&[
            u8::from(self.pose.on_ground),
            self.pose.yaw,
            self.pose.pitch,
        ]);
        Ok(())
    }
}

/// Clientbound 0x02: Entity Animation (`0` = wake up, `1` = crit, `2` = magic crit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityAnimation {
    pub id: i32,
    pub animation: u8,
}

impl Encode for EntityAnimation {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.id, out);
        out.push(self.animation);
        Ok(())
    }
}

/// Clientbound 0x7b: Swing Animation (protocol 777 arm swing broadcast).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwingAnimation {
    pub id: i32,
    pub hand: i32,
}

impl Encode for SwingAnimation {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.id, out);
        put_varint(self.hand, out); // 0 = MAIN_HAND, 1 = OFF_HAND
        put_varint(1, out); // swingType = WHACK
        put_varint(6, out); // duration = 6 ticks
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SpawnEntity {
    Player(SpawnPlayer),
    Item {
        id: i32,
        uuid: Uuid,
        position_bits: [u64; 3],
        velocity_bits: [u64; 3],
    },
}

impl SpawnEntity {
    pub fn item(id: i32, uuid: Uuid, position: [f64; 3], velocity: [f64; 3]) -> Self {
        Self::Item {
            id,
            uuid,
            position_bits: position.map(f64::to_bits),
            velocity_bits: velocity.map(f64::to_bits),
        }
    }
}

impl Encode for SpawnEntity {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        match self {
            Self::Player(player) => player.encode(out),
            Self::Item {
                id,
                uuid,
                position_bits,
                velocity_bits,
            } => {
                put_varint(*id, out);
                out.extend_from_slice(uuid.as_bytes());
                put_varint(ITEM_ENTITY_TYPE, out);
                for coord in position_bits {
                    out.extend_from_slice(&coord.to_be_bytes());
                }
                put_lp_vec3(velocity_bits.map(f64::from_bits), out);
                out.extend_from_slice(&[0, 0, 0]); // pitch, yaw, head_yaw
                put_varint(0, out); // data
                Ok(())
            }
        }
    }
}

/// Clientbound 0x67: Set Entity Velocity (`LpVec3` in protocol 777).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityVelocity {
    id: i32,
    velocity_bits: [u64; 3],
}

impl EntityVelocity {
    pub fn new(id: i32, velocity: [f64; 3]) -> Self {
        Self {
            id,
            velocity_bits: velocity.map(f64::to_bits),
        }
    }
}

impl Encode for EntityVelocity {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.id, out);
        put_lp_vec3(self.velocity_bits.map(f64::from_bits), out);
        Ok(())
    }
}

/// Clientbound 0x6f: Pickup Item animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectItem {
    pub collected_id: i32,
    pub collector_id: i32,
    pub count: i32,
}

impl Encode for CollectItem {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.collected_id, out);
        put_varint(self.collector_id, out);
        put_varint(self.count, out);
        Ok(())
    }
}

/// Clientbound 0x58: Set Entity Metadata (player sneak/sprint or dropped item stack).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityMetadata {
    Player {
        id: i32,
        sneaking: bool,
        sprinting: bool,
    },
    Item {
        id: i32,
        stack: ItemStack,
    },
}

impl Encode for EntityMetadata {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        match *self {
            Self::Player {
                id,
                sneaking,
                sprinting,
            } => {
                put_varint(id, out);
                // Index 0: Entity shared flags (type 0 = Byte).
                let flags = (u8::from(sneaking) << 1) | (u8::from(sprinting) << 3);
                out.push(0);
                put_varint(0, out);
                out.push(flags);
                // Index 6: Entity Pose (type 20 = Pose VarInt in protocol 777; 0 = STANDING, 5 = CROUCHING).
                out.push(6);
                put_varint(20, out);
                put_varint(if sneaking { 5 } else { 0 }, out);
                out.push(0xff);
            }
            Self::Item { id, stack } => {
                put_varint(id, out);
                // Index 8: ItemEntity item stack (type 7 = Slot).
                out.push(8);
                put_varint(7, out);
                put_item_stack(Some(stack), out);
                out.push(0xff);
            }
        }
        Ok(())
    }
}

/// Clientbound 0x5b: Set Equipment (main hand slot 0 + offhand slot 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityEquipment {
    pub id: i32,
    pub main_hand: Option<ItemStack>,
    pub off_hand: Option<ItemStack>,
}

impl Encode for EntityEquipment {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.id, out);
        // Top-bit-set-terminated array: bit 7 set on slot 0 (more follows), clear on slot 1.
        out.push(0x80); // slot 0 (main hand) | 0x80
        put_item_stack(self.main_hand, out);
        out.push(0x01); // slot 1 (offhand)
        put_item_stack(self.off_hand, out);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Clientbound;

    #[test]
    fn protocol_777_entity_fields_and_angle_wrap() {
        let pose = EntityPose::new([8.5, 65.0, -1.0], 270.0, -45.0, true);
        assert_eq!([pose.yaw, pose.pitch], [192, 224]);
        assert_eq!(EntityPose::new([0.0; 3], -0.5, 450.0, false).yaw, 255);
        let uuid = Uuid::from_bytes([0xAB; 16]);
        let encode = |packet: Clientbound| packet.encode().unwrap();
        let spawn = encode(
            SpawnEntity::Player(SpawnPlayer {
                id: 300,
                uuid,
                pose,
            })
            .into(),
        );
        assert_eq!(&spawn[..3], &[0x01, 0xAC, 2]);
        assert_eq!(&spawn[3..19], uuid.as_bytes());
        // EntityType::PLAYER = 159 (VarInt: 0x9f, 0x01)
        assert_eq!(&spawn[19..21], &[0x9f, 1]);
        assert_eq!(
            &spawn[21..45],
            &pose.position.map(u64::to_be_bytes).concat()
        );
        // LpVec3::ZERO (0), pitch (224), yaw (192), head_yaw (192), data (0)
        assert_eq!(&spawn[45..], &[0, 224, 192, 192, 0]);
        let teleport = encode(EntityTeleport { id: 300, pose }.into());
        assert_eq!(&teleport[..2], &[0x80, 1]); // 0x80 = VarInt [0x80, 0x01]
        assert_eq!(&teleport[2..4], &[0xAC, 2]);
        assert_eq!(&teleport[4..28], &spawn[21..45]);
        assert_eq!(&teleport[28..52], &[0u8; 24]); // deltaMovement = (0,0,0)
        assert_eq!(&teleport[52..56], &270.0f32.to_be_bytes());
        assert_eq!(&teleport[56..60], &(-45.0f32).to_be_bytes());
        assert_eq!(&teleport[60..64], &0i32.to_be_bytes()); // relatives
        assert_eq!(teleport[64], 1); // on_ground
        assert_eq!(
            encode(EntityLook { id: 300, pose }.into()),
            [0x39, 0xAC, 2, 1, 192, 224]
        );
        assert_eq!(
            encode(EntityHeadRotation { id: 300, yaw: 192 }.into()),
            [0x55, 0xAC, 2, 192]
        );
        assert_eq!(encode(RemoveEntities(vec![300]).into()), [0x4e, 1, 0xAC, 2]);
        let remove = encode(RemovePlayerInfo(vec![uuid]).into());
        assert_eq!(&remove[..2], &[0x46, 1]);
        assert_eq!(&remove[2..], uuid.as_bytes());

        // SwingAnimation (0x7b), EntityMetadata (0x65), EntityEquipment (0x68).
        assert_eq!(
            encode(SwingAnimation { id: 5, hand: 0 }.into()),
            [0x7b, 5, 0, 1, 6]
        );
        assert_eq!(
            encode(
                EntityMetadata::Player {
                    id: 5,
                    sneaking: true,
                    sprinting: true,
                }
                .into()
            ),
            [0x65, 5, 0, 0, 0x0a, 6, 20, 5, 0xff]
        );
        let eq = encode(
            EntityEquipment {
                id: 5,
                main_hand: None,
                off_hand: None,
            }
            .into(),
        );
        assert_eq!(eq, [0x68, 5, 0x80, 0, 0x01, 0]);
    }
}
