//! Paper bucket component values and their entity metadata representation.
use crate::nbt::{NbtCompound, NbtTag};

pub(crate) const FROGS: [&str; 3] = ["minecraft:cold", "minecraft:temperate", "minecraft:warm"];
pub(crate) const SIZE: &str = "minecraft:salmon/size";
pub(crate) const AXOLOTL: &str = "minecraft:axolotl/variant";
pub(crate) const PATTERN: &str = "minecraft:tropical_fish/pattern";
pub(crate) const BASE: &str = "minecraft:tropical_fish/base_color";
pub(crate) const COLOR: &str = "minecraft:tropical_fish/pattern_color";
use super::item::DYES;
const SIZES: &[&str] = &["small", "medium", "large"];
const TYPES: [(&str, &[&str]); 5] = [
    (SIZE, SIZES),
    (AXOLOTL, &["lucy", "wild", "gold", "cyan", "blue"]),
    (
        PATTERN,
        &[
            "kob",
            "flopper",
            "sunstreak",
            "stripey",
            "snooper",
            "glitter",
            "dasher",
            "blockfish",
            "brinely",
            "betty",
            "spotty",
            "clayfish",
        ],
    ),
    (BASE, DYES),
    (COLOR, DYES),
];

/// Store indices into the serialized names. Pattern wire IDs use separate
/// bytes for the base shape and the pattern within that shape.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AquaticVariants([Option<u8>; 5]);
impl AquaticVariants {
    pub const EMPTY: Self = Self([None; 5]);
    pub fn get(&self, key: &str) -> Option<i32> {
        let idx = TYPES.iter().position(|(name, _)| *name == key)?;
        let id = i32::from(self.0[idx]?);
        Some(if key == PATTERN {
            (id & 1) | ((id >> 1) << 8)
        } else {
            id
        })
    }
    pub fn set(&mut self, key: &str, value: i32) -> bool {
        let Some(idx) = TYPES.iter().position(|(name, _)| *name == key) else {
            return false;
        };
        let id = if key == PATTERN {
            if !(0..=0x501).contains(&value) || value & 0xfe != 0 {
                return false;
            }
            (value & 1) + 2 * (value >> 8)
        } else {
            value
        };
        if !(0..TYPES[idx].1.len() as i32).contains(&id) {
            return false;
        }
        self.0[idx] = Some(id as u8);
        true
    }
    pub(crate) fn known(key: &str) -> bool {
        TYPES.iter().any(|(name, _)| *name == key)
    }
    pub(super) fn write(&self, tag: &mut NbtCompound) {
        for ((name, values), id) in TYPES.into_iter().zip(self.0) {
            if let Some(id) = id {
                tag.insert(name, NbtTag::String(values[id as usize].into()));
            }
        }
    }
    pub(super) fn read(tag: &NbtCompound) -> Self {
        Self(TYPES.map(|(name, values)| {
            let value = tag.get_string(name)?;
            values.iter().position(|v| *v == value).map(|id| id as u8)
        }))
    }
}

use super::{Ageable, Collider, ItemStack, LivingStats, MobCore, MobKind};

#[derive(Default)]
pub(crate) struct SquidState {
    pub movement: crate::core::Vec3,
    pub phase: f32,
    pub speed: f32,
    pub flee_ticks: u32,
    pub dark: i32,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct DolphinState {
    pub grant_grace: bool,
    pub launch: bool,
    pub moisture: i32,
    pub fed: bool,
    pub treasure: Option<crate::core::BlockPos>,
    pub swimmer: Option<i32>,
    pub item: Option<i32>,
    pub cooldown: u64,
    pub guardian: Option<crate::core::BlockPos>,
    pub riders: [Option<i32>; 2],
    pub ahead: [bool; 2],
    pub repath: [u8; 2],
}

/// Runtime links use generational handles so a released fish cannot inherit
/// another entity's school after an ID is reused. Never written to NBT.
#[derive(Default)]
pub(crate) struct FishSchool {
    pub leader: Option<hecs::Entity>,
    pub followers: Vec<hecs::Entity>,
    pub search_delay: Option<u32>,
    pub repath: u8,
}

/// Bucketable species and frogs share appearance data. Axolotls use the normal
/// Ageable clock, while tadpoles count ticks upwards from hatching.
#[derive(Debug, Clone, Default)]
pub(crate) struct AquaticMob {
    pub name: Option<String>,
    pub from_bucket: bool,
    pub variant: i32,
    pub age_locked: bool,
    pub tadpole_ticks: i32,
    pub hunting_cooldown: i64,
    pub play_dead: u16,
    /// Transient tongue animation. Target IDs do not survive a world reload.
    pub tongue_target: Option<i32>,
    pub pose: u8,
    pub puff: u8,
    pub swim_speed: f32,
    pub(crate) panic_damage_tick: Option<u64>,
    inflate: u8,
    deflate: u8,
}

impl AquaticMob {
    pub fn new(kind: MobKind) -> Self {
        Self {
            variant: i32::from(matches!(
                kind.entity_type_name(),
                "minecraft:salmon" | "minecraft:frog"
            )),
            ..Self::default()
        }
    }

    pub fn supports(kind: MobKind) -> bool {
        kind.water_bucket_item().is_some() || kind.entity_type_name() == "minecraft:frog"
    }

    pub fn tick_puff(&mut self, scared: bool) -> bool {
        let old = self.puff;
        if scared {
            self.deflate = 0;
            self.inflate = self.inflate.saturating_add(1);
            if self.puff == 0 {
                self.puff = 1;
            } else if self.inflate > 40 {
                self.puff = 2;
            }
        } else {
            self.inflate = 0;
            if self.puff == 2 && self.deflate > 60 {
                self.puff = 1;
            } else if self.puff == 1 && self.deflate > 100 {
                self.puff = 0;
            }
            self.deflate = self.deflate.saturating_add(1);
        }
        old != self.puff
    }

    pub fn collider(&self, kind: MobKind, baby: bool) -> Collider {
        let mut collider = Collider::for_mob(kind, baby);
        let scale = match kind.entity_type_name() {
            "minecraft:salmon" => (self.variant + 1) as f64 * 0.5,
            "minecraft:pufferfish" => [0.5, 0.7, 1.0][self.puff as usize],
            _ => 1.,
        };
        collider.half_width *= scale;
        collider.height *= scale;
        collider
    }

    pub fn capture(
        &self,
        kind: MobKind,
        age: Option<&Ageable>,
        stack: &mut ItemStack,
        tag: &mut NbtCompound,
    ) {
        let comp = stack.components_mut();
        comp.custom_name = self.name.clone();
        let variants = &mut comp.aquatic_variants;
        match kind.entity_type_name() {
            "minecraft:salmon" => {
                variants.set(SIZE, self.variant);
            }
            "minecraft:tropical_fish" => {
                variants.set(PATTERN, self.variant & 0xffff);
                variants.set(BASE, (self.variant >> 16) & 255);
                variants.set(COLOR, (self.variant >> 24) & 255);
            }
            "minecraft:axolotl" => {
                variants.set(AXOLOTL, self.variant);
                if self.hunting_cooldown > 0 {
                    tag.insert("HuntingCooldown", NbtTag::Long(self.hunting_cooldown));
                }
            }
            _ => {}
        }
        if matches!(
            kind.entity_type_name(),
            "minecraft:tadpole" | "minecraft:axolotl"
        ) {
            tag.insert(
                "Age",
                NbtTag::Int(age.map_or(self.tadpole_ticks, |a| a.age_ticks)),
            );
            tag.insert("AgeLocked", NbtTag::Byte(self.age_locked.into()));
        }
    }

    pub fn release(builder: &mut hecs::EntityBuilder, kind: MobKind, stack: &ItemStack) {
        let comp = stack.components();
        let data = comp.bucket_entity_data.as_deref();
        let variants = comp.aquatic_variants;
        let mut fish = Self::new(kind);
        fish.name = comp.custom_name.clone();
        fish.from_bucket = true;
        fish.age_locked = data
            .and_then(|t| t.get_byte("AgeLocked"))
            .is_some_and(|v| v != 0);
        let ticks = data.and_then(|t| t.get_int("Age")).unwrap_or_default();
        match kind.entity_type_name() {
            "minecraft:salmon" => fish.variant = variants.get(SIZE).unwrap_or(1),
            "minecraft:tropical_fish" => {
                fish.variant = variants.get(PATTERN).unwrap_or_default()
                    | (variants.get(BASE).unwrap_or_default() << 16)
                    | (variants.get(COLOR).unwrap_or_default() << 24)
            }
            "minecraft:axolotl" => {
                fish.hunting_cooldown = data
                    .and_then(|d| d.get_long("HuntingCooldown"))
                    .unwrap_or_default()
                    .max(0);
                fish.variant = variants.get(AXOLOTL).unwrap_or_default();
                if let Some(age) = builder.get_mut::<&mut Ageable>() {
                    age.age_ticks = ticks;
                    age.is_baby = ticks < 0;
                }
            }
            "minecraft:tadpole" => fish.tadpole_ticks = ticks.max(0),
            _ => {}
        }
        if let Some(core) = builder.get_mut::<&mut MobCore>() {
            core.persistence_required = true;
        }
        if let Some(health) = data
            .and_then(|t| t.get_float("Health"))
            .filter(|h| h.is_finite() && *h > 0.)
            && let Some(living) = builder.get_mut::<&mut LivingStats>()
        {
            living.health = health.min(living.max_health);
        }
        fish.install(builder, kind);
    }

    fn install(self, builder: &mut hecs::EntityBuilder, kind: MobKind) {
        let baby = builder.get::<&Ageable>().is_some_and(|age| age.is_baby);
        builder.add(self.collider(kind, baby));
        builder.add(self);
    }

    pub fn save(&self, kind: MobKind, tag: &mut NbtCompound) {
        if let Some(name) = &self.name {
            tag.insert("CustomName", NbtTag::String(name.clone()));
        }
        if kind.entity_type_name() == "minecraft:frog" {
            tag.insert(
                "variant",
                NbtTag::String(FROGS[self.variant as usize].into()),
            );
            return;
        }
        if kind.entity_type_name() == "minecraft:pufferfish" {
            tag.insert("PuffState", NbtTag::Int(self.puff.into()));
        }
        if self.hunting_cooldown > 0 {
            tag.insert("ZCraftHuntingCooldown", NbtTag::Long(self.hunting_cooldown));
        }
        tag.insert("FromBucket", NbtTag::Byte(self.from_bucket.into()));
        match kind.entity_type_name() {
            "minecraft:salmon" => {
                tag.insert("type", NbtTag::String(SIZES[self.variant as usize].into()));
            }
            "minecraft:axolotl" | "minecraft:tropical_fish" => {
                tag.insert("Variant", NbtTag::Int(self.variant));
            }
            "minecraft:tadpole" => {
                tag.insert("Age", NbtTag::Int(self.tadpole_ticks));
            }
            _ => {}
        }
        if self.age_locked {
            tag.insert("AgeLocked", NbtTag::Byte(1));
        }
    }

    pub fn load(builder: &mut hecs::EntityBuilder, kind: MobKind, tag: &NbtCompound) {
        let mut fish = Self::new(kind);
        fish.name = tag
            .get_string("CustomName")
            .or_else(|| tag.get_compound("CustomName")?.get_string("text"))
            .map(str::to_owned);
        fish.hunting_cooldown = tag
            .get_long("ZCraftHuntingCooldown")
            .unwrap_or_default()
            .max(0);
        if kind.entity_type_name() == "minecraft:frog" {
            fish.variant = FROGS
                .iter()
                .position(|name| Some(*name) == tag.get_string("variant"))
                .unwrap_or(1) as i32;
        }
        fish.puff = tag.get_int("PuffState").unwrap_or_default().clamp(0, 2) as u8;
        fish.age_locked = tag.get_byte("AgeLocked").unwrap_or(0) != 0;
        fish.from_bucket = tag.get_byte("FromBucket").unwrap_or(0) != 0;
        match kind.entity_type_name() {
            "minecraft:salmon" => {
                fish.variant = SIZES
                    .iter()
                    .position(|s| Some(*s) == tag.get_string("type"))
                    .unwrap_or(1) as i32
            }
            "minecraft:axolotl" => {
                fish.variant = tag
                    .get_int("Variant")
                    .filter(|v| (0..5).contains(v))
                    .unwrap_or_default()
            }
            "minecraft:tropical_fish" => fish.variant = tag.get_int("Variant").unwrap_or_default(),
            "minecraft:tadpole" => {
                fish.tadpole_ticks = tag.get_int("Age").unwrap_or_default().max(0)
            }
            _ => {}
        }
        fish.install(builder, kind);
    }
}

#[test]
fn pufferfish_thresholds_match_paper() {
    let mut fish = AquaticMob::default();
    assert!(fish.tick_puff(true));
    for _ in 1..40 {
        assert!(!fish.tick_puff(true));
    }
    assert!(fish.tick_puff(true));
    assert_eq!(fish.puff, 2);
    for _ in 0..61 {
        assert!(!fish.tick_puff(false));
    }
    assert!(fish.tick_puff(false));
    assert_eq!(fish.puff, 1);
    for _ in 62..101 {
        assert!(!fish.tick_puff(false));
    }
    assert!(fish.tick_puff(false));
    assert_eq!(fish.puff, 0);
}

/// Only the nesting beach and pregnancy persist across a reload.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TurtleState {
    pub home: crate::core::BlockPos,
    pub egg: bool,
    pub digging: u16,
    pub nest: Option<crate::core::BlockPos>,
    pub water: Option<crate::core::BlockPos>,
    pub travel: Option<crate::core::BlockPos>,
    pub search: [u16; 2],
    pub tries: [u16; 2],
    pub home_ticks: u16,
    pub speed: f64,
}
impl TurtleState {
    pub fn new(home: crate::core::BlockPos) -> Self {
        Self {
            home,
            egg: false,
            digging: 0,
            nest: None,
            water: None,
            travel: None,
            search: [0; 2],
            tries: [0; 2],
            home_ticks: 0,
            speed: 0.,
        }
    }
}
