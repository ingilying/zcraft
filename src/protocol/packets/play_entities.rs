//! Entity packets for Minecraft Java 26.3 (protocol 777).
use crate::{
    game::ItemStack,
    protocol::{Encode, Reader, packets::play_blocks::put_item_stack, put_varint},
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

/// Decode a 3D vector encoded with Protocol 777's `LpVec3` format (`LpVec3.read`).
pub(crate) fn read_lp_vec3(reader: &mut Reader<'_>) -> io::Result<[f64; 3]> {
    let lowest = u64::from(reader.take(1)?[0]);
    if lowest == 0 {
        return Ok([0.0; 3]);
    }
    let middle = u64::from(reader.take(1)?[0]);
    let highest = u64::from(u32::from_be_bytes(reader.take(4)?.try_into().unwrap()));
    let buffer = (highest << 16) | (middle << 8) | lowest;
    let mut scale = lowest & 3;
    if (lowest & 4) == 4 {
        let extra = reader.varint()? as u32;
        scale |= u64::from(extra) << 2;
    }
    let unpack = |v: u64| ((v & 32767) as f64).min(32766.0) * 2.0 / 32766.0 - 1.0;
    let s = scale as f64;
    Ok([
        unpack(buffer >> 3) * s,
        unpack(buffer >> 18) * s,
        unpack(buffer >> 33) * s,
    ])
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
    Living {
        id: i32,
        uuid: Uuid,
        entity_type: i32,
        pose: EntityPose,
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

    pub fn living(
        id: i32,
        uuid: Uuid,
        entity_type: i32,
        pose: EntityPose,
        velocity: [f64; 3],
    ) -> Self {
        Self::Living {
            id,
            uuid,
            entity_type,
            pose,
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
            Self::Living {
                id,
                uuid,
                entity_type,
                pose,
                velocity_bits,
            } => {
                put_varint(*id, out);
                out.extend_from_slice(uuid.as_bytes());
                put_varint(*entity_type, out);
                pose.encode_position(out);
                put_lp_vec3(velocity_bits.map(f64::from_bits), out);
                out.extend_from_slice(&[pose.pitch, pose.yaw, pose.yaw]);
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

    pub fn velocity(&self) -> [f64; 3] {
        self.velocity_bits.map(f64::from_bits)
    }
}

impl Encode for EntityVelocity {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.id, out);
        put_lp_vec3(self.velocity_bits.map(f64::from_bits), out);
        Ok(())
    }
}

/// Clientbound 0x7f: Pickup Item animation.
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

/// Clientbound 0x19: Damage Event (`ClientboundDamageEventPacket`, protocol 777).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DamageEvent {
    pub entity_id: i32,
    pub source_type_id: i32,
    pub source_cause_id: i32,
    pub source_direct_id: i32,
    source_position_bits: Option<[u64; 3]>,
}

impl DamageEvent {
    pub fn new(
        entity_id: i32,
        source_type_id: i32,
        source_cause_id: Option<i32>,
        source_direct_id: Option<i32>,
        source_position: Option<[f64; 3]>,
    ) -> Self {
        Self {
            entity_id,
            source_type_id,
            source_cause_id: source_cause_id.unwrap_or(-1),
            source_direct_id: source_direct_id.unwrap_or(-1),
            source_position_bits: source_position.map(|p| p.map(f64::to_bits)),
        }
    }
}

impl Encode for DamageEvent {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.entity_id, out);
        // `DamageType.STREAM_CODEC` = `ByteBufCodecs.holderRegistry(DAMAGE_TYPE)` (0-based VarInt).
        put_varint(self.source_type_id, out);
        // Optional entity IDs are written as `id + 1` (0 = absent).
        put_varint(self.source_cause_id.saturating_add(1), out);
        put_varint(self.source_direct_id.saturating_add(1), out);
        match self.source_position_bits {
            Some(bits) => {
                out.push(1);
                for coord in bits {
                    out.extend_from_slice(&coord.to_be_bytes());
                }
            }
            None => out.push(0),
        }
        Ok(())
    }
}

/// Clientbound 0x65: Set Entity Metadata (player flags/air/pose or dropped item stack).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityMetadata {
    Player {
        id: i32,
        on_fire: bool,
        sneaking: bool,
        sprinting: bool,
        air_supply: Option<i32>,
    },
    Item {
        id: i32,
        stack: ItemStack,
    },
    Living {
        id: i32,
        on_fire: bool,
        health_bits: u32,
    },
}

impl EntityMetadata {
    pub fn living(id: i32, on_fire: bool, health: f32) -> Self {
        Self::Living {
            id,
            on_fire,
            health_bits: health.to_bits(),
        }
    }
}

impl Encode for EntityMetadata {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        match *self {
            Self::Player {
                id,
                on_fire,
                sneaking,
                sprinting,
                air_supply,
            } => {
                put_varint(id, out);
                // Index 0: Entity shared flags (type 0 = Byte): bit 0 = on fire, bit 1 = sneaking, bit 3 = sprinting.
                let flags = u8::from(on_fire)
                    | (u8::from(sneaking) << 1)
                    | (u8::from(sprinting) << 3);
                out.push(0);
                put_varint(0, out);
                out.push(flags);
                // Index 1: Air supply ticks (type 1 = VarInt, 0..=300).
                if let Some(air) = air_supply {
                    out.push(1);
                    put_varint(1, out);
                    put_varint(air, out);
                }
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
            Self::Living {
                id,
                on_fire,
                health_bits,
            } => {
                put_varint(id, out);
                // Index 0: Entity shared flags (type 0 = Byte): bit 0 = on fire.
                out.push(0);
                put_varint(0, out);
                out.push(u8::from(on_fire));
                // Index 9: LivingEntity.DATA_HEALTH_ID (type 3 = Float).
                out.push(9);
                put_varint(3, out);
                out.extend_from_slice(&health_bits.to_be_bytes());
                out.push(0xff);
            }
        }
        Ok(())
    }
}

/// Clientbound 0x68: Set Equipment (main hand, offhand, and 4 humanoid armor slots).
/// Wire slot ordinals match `EquipmentSlot.ordinal()`:
/// `0 = MAINHAND, 1 = OFFHAND, 2 = FEET, 3 = LEGS, 4 = CHEST, 5 = HEAD`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityEquipment {
    pub id: i32,
    pub main_hand: Option<ItemStack>,
    pub off_hand: Option<ItemStack>,
    /// Optional armor slots in `[feet, legs, chest, head]` order.
    pub armor: Option<[Option<ItemStack>; 4]>,
}

impl Encode for EntityEquipment {
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        put_varint(self.id, out);
        match self.armor {
            None => {
                out.push(0x80); // slot 0 (main hand) | continue
                put_item_stack(self.main_hand, out);
                out.push(0x01); // slot 1 (offhand)
                put_item_stack(self.off_hand, out);
            }
            Some([feet, legs, chest, head]) => {
                let entries = [
                    (0u8, self.main_hand),
                    (1u8, self.off_hand),
                    (2u8, feet),
                    (3u8, legs),
                    (4u8, chest),
                    (5u8, head),
                ];
                for (idx, (slot, stack)) in entries.into_iter().enumerate() {
                    let cont = if idx + 1 < entries.len() { 0x80 } else { 0 };
                    out.push(slot | cont);
                    put_item_stack(stack, out);
                }
            }
        }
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
                    on_fire: false,
                    sneaking: true,
                    sprinting: true,
                    air_supply: None,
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
                armor: None,
            }
            .into(),
        );
        assert_eq!(eq, [0x68, 5, 0x80, 0, 0x01, 0]);

        // 6-slot EntityEquipment with armor slots 2..=5.
        let eq_full = encode(
            EntityEquipment {
                id: 5,
                main_hand: None,
                off_hand: None,
                armor: Some([None, None, None, None]),
            }
            .into(),
        );
        assert_eq!(
            eq_full,
            [
                0x68, 5, 0x80, 0, 0x81, 0, 0x82, 0, 0x83, 0, 0x84, 0, 0x05, 0
            ]
        );

        // EntityMetadata::Player with on_fire (0x01) + air_supply (index 1, serializer 1, VarInt 150 = [0x96, 0x01]).
        assert_eq!(
            encode(
                EntityMetadata::Player {
                    id: 5,
                    on_fire: true,
                    sneaking: false,
                    sprinting: false,
                    air_supply: Some(150),
                }
                .into()
            ),
            [0x65, 5, 0, 0, 0x01, 1, 1, 0x96, 1, 6, 20, 0, 0xff]
        );

        // DamageEvent (0x19) without optional entity/position vs with attacker & position.
        assert_eq!(
            encode(DamageEvent::new(7, 12, None, None, None).into()),
            [0x19, 7, 12, 0, 0, 0]
        );
        let dmg_full = encode(DamageEvent::new(7, 12, Some(3), Some(3), Some([1.0, 2.0, 3.0])).into());
        assert_eq!(&dmg_full[..6], &[0x19, 7, 12, 4, 4, 1]);
        assert_eq!(dmg_full.len(), 6 + 24);

        // LpVec3 encode/decode roundtrip (zero, unit-range, and scaled > 1.0).
        for vec in [[0.0, 0.0, 0.0], [0.25, -0.5, 0.75], [3.5, -1.25, 2.0]] {
            let mut buf = Vec::new();
            put_lp_vec3(vec, &mut buf);
            let mut reader = Reader::new(&buf);
            let decoded = read_lp_vec3(&mut reader).unwrap();
            reader.finish().unwrap();
            for i in 0..3 {
                assert!(
                    (decoded[i] - vec[i]).abs() < 2e-3,
                    "LpVec3 mismatch at axis {i}: expected {}, got {}",
                    vec[i],
                    decoded[i]
                );
            }
        }
    }
}
