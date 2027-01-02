//! `SynchedEntityData` metadata framework and MC 26.3 serializer IDs (Phase 5 Step 3).

use crate::entity::ItemStack;
use crate::nbt::{NbtCompound, NbtTag};

use super::codec::{PacketReader, PacketWriter};
use super::error::Result;

pub const DATA_SHARED_FLAGS: u8 = 0;
pub const DATA_CUSTOM_NAME: u8 = 2;
pub const DATA_AIR_SUPPLY_ID: u8 = 1;
pub const DATA_POSE: u8 = 6;
pub const DATA_TICKS_FROZEN: u8 = 7;
pub const DATA_ITEM: u8 = 8;
pub const DATA_LIVING_FLAGS: u8 = 8;
pub const DATA_HEALTH: u8 = 9;
pub const DATA_SLEEPING_POS: u8 = 14;
pub const DATA_MAIN_HAND: u8 = 15;
pub const DATA_SKIN_PARTS: u8 = 16;

// Mob / subclass SynchedEntityData indices (Entity 0..=7 -> LivingEntity 8..=14 -> Mob 15)
pub const DATA_MOB_FLAGS: u8 = 15;
pub const DATA_AGEABLE_BABY: u8 = 16;
pub const DATA_AGEABLE_AGE_LOCKED: u8 = 17;
pub const DATA_PIGLIN_BABY: u8 = 17;
pub const DATA_SHEEP_WOOL: u8 = 18;
pub const DATA_CREEPER_SWELL_DIR: u8 = 16;
pub const DATA_CREEPER_IS_POWERED: u8 = 17;
pub const DATA_CREEPER_IS_IGNITED: u8 = 18;
pub const DATA_WITCH_USING_ITEM: u8 = 17;
pub const DATA_OCELOT_TRUSTING: u8 = 18;
pub const DATA_TAME_FLAGS: u8 = 18;
pub const DATA_WOLF_INTERESTED: u8 = 20;

pub(crate) fn wolf_pose_entries((flags, interested): (u8, bool)) -> [(u8, EntityDataValue); 2] {
    [
        (DATA_TAME_FLAGS, EntityDataValue::Byte(flags)),
        (DATA_WOLF_INTERESTED, EntityDataValue::Boolean(interested)),
    ]
}
pub const DATA_BAT_FLAGS: u8 = 16;
pub const DATA_SPIDER_FLAGS: u8 = 16;
pub const DATA_BOGGED_SHEARED: u8 = 16;
pub const DATA_BLAZE_FLAGS: u8 = 16;
pub const DATA_GUARDIAN_ATTACK_TARGET: u8 = 17;
pub const DATA_ENDERMAN_CARRY_STATE: u8 = 16;
pub const DATA_ENDERMAN_CREEPY: u8 = 17;
pub const DATA_ENDERMAN_STARED_AT: u8 = 18;
pub const DATA_VILLAGER_UNHAPPY_COUNTER: u8 = 18;
pub const DATA_VILLAGER_DATA: u8 = 19;
pub const DATA_ZOMBIE_DROWNED_CONVERSION: u8 = 18;
pub const DATA_ZOMBIE_VILLAGER_CONVERTING: u8 = 19;
pub const DATA_ZOMBIE_VILLAGER_DATA: u8 = 20;
pub const DATA_DRAGON_PHASE: u8 = 16;

pub const POSE_STANDING: u8 = 0;
pub const POSE_FALL_FLYING: u8 = 1;
pub const POSE_SLEEPING: u8 = 2;
pub const POSE_SWIMMING: u8 = 3;
pub const POSE_CROUCHING: u8 = 5;
pub const POSE_SITTING: u8 = 10;

/// Core MC 26.3 `EntityDataSerializers` values.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum EntityDataValue {
    Byte(u8),
    VarInt(i32),
    VarLong(i64),
    Float(f32),
    OptionalComponent(Option<String>),
    ItemStack(ItemStack),
    Boolean(bool),
    OptionalBlockPos(Option<crate::core::BlockPos>),
    OptionalLivingEntity(Option<uuid::Uuid>),
    OptionalBlockState(u32),
    VillagerData {
        villager_type: i32,
        profession: i32,
        level: i32,
    },
    OptionalUnsignedInt(Option<i32>),
    FrogVariant(i32),
    SnifferState(i32),
    CopperGolemState(i32),
    CopperWeather(i32),
    ArmadilloState(i32),
    Pose(u8),
    HumanoidArm(u8),
}

pub(crate) fn aquatic_metadata(
    entries: &mut Vec<(u8, EntityDataValue)>,
    kind: crate::entity::MobKind,
    fish: &crate::entity::aquatic::AquaticMob,
) {
    use EntityDataValue::{Boolean, OptionalComponent, VarInt};
    if fish.name.is_some() {
        entries.push((DATA_CUSTOM_NAME, OptionalComponent(fish.name.clone())));
    }
    if kind.entity_type_name() == "minecraft:frog" {
        entries.push((18, EntityDataValue::FrogVariant(fish.variant)));
        entries.push((19, EntityDataValue::OptionalUnsignedInt(fish.tongue_target)));
        entries.push((DATA_POSE, EntityDataValue::Pose(fish.pose)));
        return;
    }
    // AbstractFish starts after Mob. Axolotl inherits two AgeableMob fields
    // and has a playing-dead flag between variant and from-bucket.
    if kind.entity_type_name() == "minecraft:axolotl" {
        entries.push((DATA_AGEABLE_AGE_LOCKED, Boolean(fish.age_locked)));
        entries.push((18, VarInt(fish.variant)));
        entries.push((19, Boolean(fish.play_dead > 0)));
        entries.push((20, Boolean(fish.from_bucket)));
    } else {
        entries.push((16, Boolean(fish.from_bucket)));
        match kind.entity_type_name() {
            "minecraft:salmon" | "minecraft:tropical_fish" => {
                entries.push((17, VarInt(fish.variant)))
            }
            "minecraft:pufferfish" => entries.push((17, VarInt(fish.puff.into()))),
            "minecraft:tadpole" => entries.push((17, Boolean(fish.age_locked))),
            _ => {}
        }
    }
}

impl EntityDataValue {
    pub const fn serializer_id(&self) -> i32 {
        match self {
            Self::Byte(_) => 0,
            Self::VarInt(_) => 1,
            Self::VarLong(_) => 2,
            Self::Float(_) => 3,
            Self::OptionalComponent(_) => 6,
            Self::ItemStack(_) => 7,
            Self::Boolean(_) => 8,
            Self::OptionalBlockPos(_) => 11,
            Self::OptionalLivingEntity(_) => 13,
            Self::OptionalBlockState(_) => 15,
            Self::VillagerData { .. } => 18,
            Self::OptionalUnsignedInt(_) => 19,
            Self::Pose(_) => 20,
            Self::FrogVariant(_) => 27,
            Self::SnifferState(_) => 35,
            Self::CopperGolemState(_) => 37,
            Self::CopperWeather(_) => 38,
            Self::ArmadilloState(_) => 36,
            Self::HumanoidArm(_) => 42,
        }
    }

    pub fn encode(&self, w: &mut PacketWriter) -> Result<()> {
        w.write_varint(self.serializer_id());
        match self {
            Self::Byte(v) => w.write_u8(*v),
            Self::VarLong(v) => w.write_varlong(*v),
            Self::VarInt(v)
            | Self::SnifferState(v)
            | Self::CopperGolemState(v)
            | Self::CopperWeather(v)
            | Self::ArmadilloState(v)
            | Self::FrogVariant(v) => w.write_varint(*v),
            Self::Float(v) => w.write_f32(*v),
            Self::OptionalComponent(Some(text)) => {
                w.write_bool(true);
                let mut comp = NbtCompound::new();
                comp.insert("text", NbtTag::String(text.clone()));
                w.write_network_nbt(Some(&NbtTag::Compound(comp)))?;
            }
            Self::OptionalComponent(None) => w.write_bool(false),
            Self::ItemStack(stack) => stack.encode_network(w),
            Self::Boolean(v) => w.write_bool(*v),
            Self::OptionalBlockPos(Some(pos)) => {
                w.write_bool(true);
                w.write_block_pos(*pos);
            }
            Self::OptionalBlockPos(None) => w.write_bool(false),
            Self::OptionalLivingEntity(id) => {
                w.write_bool(id.is_some());
                if let Some(uuid) = id {
                    w.write_uuid(*uuid);
                }
            }
            Self::OptionalBlockState(state_id) => w.write_varint(*state_id as i32),
            Self::VillagerData {
                villager_type,
                profession,
                level,
            } => {
                w.write_varint(*villager_type);
                w.write_varint(*profession);
                w.write_varint(*level);
            }
            Self::OptionalUnsignedInt(id) => w.write_varint(id.map_or(0, |v| v.wrapping_add(1))),
            Self::Pose(v) => w.write_varint(i32::from(*v)),
            Self::HumanoidArm(v) => w.write_varint(i32::from(*v)),
        }
        Ok(())
    }

    pub fn decode(serializer: i32, r: &mut PacketReader<'_>) -> Result<Self> {
        Ok(match serializer {
            0 => Self::Byte(r.read_u8()?),
            1 => Self::VarInt(r.read_varint()?),
            2 => Self::VarLong(r.read_varlong()?),
            3 => Self::Float(r.read_f32()?),
            6 => {
                if r.read_bool()? {
                    let text = match r.read_network_nbt()? {
                        Some(NbtTag::String(s)) => s,
                        Some(NbtTag::Compound(c)) => {
                            c.get_string("text").unwrap_or_default().to_owned()
                        }
                        _ => String::new(),
                    };
                    Self::OptionalComponent(Some(text))
                } else {
                    Self::OptionalComponent(None)
                }
            }
            7 => Self::ItemStack(ItemStack::decode_network_trusted(r)?),
            8 => Self::Boolean(r.read_bool()?),
            11 => {
                if r.read_bool()? {
                    Self::OptionalBlockPos(Some(r.read_block_pos()?))
                } else {
                    Self::OptionalBlockPos(None)
                }
            }
            13 => Self::OptionalLivingEntity(if r.read_bool()? {
                Some(r.read_uuid()?)
            } else {
                None
            }),
            15 => Self::OptionalBlockState(r.read_varint()? as u32),
            18 => Self::VillagerData {
                villager_type: r.read_varint()?,
                profession: r.read_varint()?,
                level: r.read_varint()?,
            },
            19 => Self::OptionalUnsignedInt(match r.read_varint()? {
                0 => None,
                n => Some(n.wrapping_sub(1)),
            }),
            20 => Self::Pose(r.read_varint()?.clamp(0, 255) as u8),
            27 => Self::FrogVariant(r.read_varint()?),
            35 => Self::SnifferState(r.read_varint()?),
            37 => Self::CopperGolemState(r.read_varint()?),
            38 => Self::CopperWeather(r.read_varint()?),
            36 => Self::ArmadilloState(r.read_varint()?),
            42 => Self::HumanoidArm(r.read_varint()?.clamp(0, 255) as u8),
            other => {
                return Err(crate::protocol::ProtocolError::InvalidData(format!(
                    "unknown entity data serializer {other}"
                )));
            }
        })
    }
}

/// Encodes `ClientboundSetEntityDataPacket` (`id = 101`).
pub fn encode_set_entity_data(
    entity_id: i32,
    entries: &[(u8, EntityDataValue)],
) -> Result<Vec<u8>> {
    let mut w = PacketWriter::with_capacity(32);
    w.write_varint(entity_id);
    for (index, value) in entries {
        w.write_u8(*index);
        value.encode(&mut w)?;
    }
    w.write_u8(0xFF);
    Ok(w.into_bytes().to_vec())
}

/// Decodes the packet body into `(entity_id, entries)`.
pub fn decode_set_entity_data(body: &[u8]) -> Result<(i32, Vec<(u8, EntityDataValue)>)> {
    let mut r = PacketReader::new(body);
    let entity_id = r.read_varint()?;
    let mut entries = Vec::new();
    loop {
        let index = r.read_u8()?;
        if index == 0xFF {
            break;
        }
        let serializer = r.read_varint()?;
        entries.push((index, EntityDataValue::decode(serializer, &mut r)?));
    }
    Ok((entity_id, entries))
}

/// Encodes `ClientboundSetEquipmentPacket` (`id = 104`). Slot indices follow EquipmentSlot
/// (0 mainhand, 1 offhand, 2 feet, 3 legs, 4 chest, 5 head); 0x80 marks more entries.
pub fn encode_set_equipment(entity_id: i32, slots: &[(u8, ItemStack)]) -> Vec<u8> {
    let mut w = PacketWriter::with_capacity(24);
    w.write_varint(entity_id);
    for (i, (slot, stack)) in slots.iter().enumerate() {
        let mut s = *slot;
        if i + 1 < slots.len() {
            s |= 0x80;
        }
        w.write_u8(s);
        stack.encode_network(&mut w);
    }
    w.into_bytes().to_vec()
}

/// Player shared flags bits.
pub const FLAG_ON_FIRE: u8 = 0x01;
pub const FLAG_CROUCHING: u8 = 0x02;
pub const FLAG_SPRINTING: u8 = 0x08;
pub const FLAG_SWIMMING: u8 = 0x10;
pub const FLAG_FALL_FLYING: u8 = 0x80;

/// Computes the player `DATA_SHARED_FLAGS` byte.
pub fn shared_flags(on_fire: bool, crouching: bool, sprinting: bool) -> u8 {
    shared_flags_full(on_fire, crouching, sprinting, false, false)
}

/// Computes the full `DATA_SHARED_FLAGS` byte including swimming and elytra fall-flying.
pub fn shared_flags_full(
    on_fire: bool,
    crouching: bool,
    sprinting: bool,
    swimming: bool,
    fall_flying: bool,
) -> u8 {
    let mut flags = 0;
    if on_fire {
        flags |= FLAG_ON_FIRE;
    }
    if crouching {
        flags |= FLAG_CROUCHING;
    }
    if sprinting {
        flags |= FLAG_SPRINTING;
    }
    if swimming {
        flags |= FLAG_SWIMMING;
    }
    if fall_flying {
        flags |= FLAG_FALL_FLYING;
    }
    flags
}

/// Fixed pose byte for sneaking.
pub const fn player_pose(sneaking: bool) -> u8 {
    if sneaking {
        POSE_CROUCHING
    } else {
        POSE_STANDING
    }
}
