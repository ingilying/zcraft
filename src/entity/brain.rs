//! Paper 26.3 `Brain`, typed `MemoryModuleType` / `MemorySlot`, `SensorType`, `Activity`,
//! and `Timeline`-backed `BrainSchedule` foundations.
//!
//! Kept in a dedicated ECS component ([`MobBrain`]) mounted only on Brain-driven species so
//! non-Brain mobs incur zero overhead and `MobCore` stays compact (`<= 40` bytes).

use std::collections::{HashMap, HashSet};

use uuid::Uuid;

use crate::core::{BlockPos, Vec3};
use crate::nbt::{NbtCompound, NbtTag};
use crate::world::noise::LegacyRandomSource;

use super::EntityId;
use super::ai::MobKind;
use super::nbt_codec::{uuid_from_int_array, uuid_to_int_array};

/// Paper `net.minecraft.world.entity.schedule.Activity` (all 26 built-in activities).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Activity {
    Core = 0,
    Idle = 1,
    Work = 2,
    Play = 3,
    Rest = 4,
    Meet = 5,
    Panic = 6,
    Raid = 7,
    PreRaid = 8,
    Hide = 9,
    Fight = 10,
    Celebrate = 11,
    AdmireItem = 12,
    Avoid = 13,
    Ride = 14,
    PlayDead = 15,
    LongJump = 16,
    Ram = 17,
    Tongue = 18,
    Swim = 19,
    LaySpawn = 20,
    Sniff = 21,
    Investigate = 22,
    Roar = 23,
    Emerge = 24,
    Dig = 25,
}

impl Activity {
    pub const ALL: [Self; 26] = [
        Self::Core,
        Self::Idle,
        Self::Work,
        Self::Play,
        Self::Rest,
        Self::Meet,
        Self::Panic,
        Self::Raid,
        Self::PreRaid,
        Self::Hide,
        Self::Fight,
        Self::Celebrate,
        Self::AdmireItem,
        Self::Avoid,
        Self::Ride,
        Self::PlayDead,
        Self::LongJump,
        Self::Ram,
        Self::Tongue,
        Self::Swim,
        Self::LaySpawn,
        Self::Sniff,
        Self::Investigate,
        Self::Roar,
        Self::Emerge,
        Self::Dig,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Idle => "idle",
            Self::Work => "work",
            Self::Play => "play",
            Self::Rest => "rest",
            Self::Meet => "meet",
            Self::Panic => "panic",
            Self::Raid => "raid",
            Self::PreRaid => "pre_raid",
            Self::Hide => "hide",
            Self::Fight => "fight",
            Self::Celebrate => "celebrate",
            Self::AdmireItem => "admire_item",
            Self::Avoid => "avoid",
            Self::Ride => "ride",
            Self::PlayDead => "play_dead",
            Self::LongJump => "long_jump",
            Self::Ram => "ram",
            Self::Tongue => "tongue",
            Self::Swim => "swim",
            Self::LaySpawn => "lay_spawn",
            Self::Sniff => "sniff",
            Self::Investigate => "investigate",
            Self::Roar => "roar",
            Self::Emerge => "emerge",
            Self::Dig => "dig",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        let bare = name.strip_prefix("minecraft:").unwrap_or(name);
        Self::ALL.into_iter().find(|a| a.name() == bare)
    }
}

/// Paper `net.minecraft.world.entity.ai.memory.MemoryStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryStatus {
    ValuePresent,
    ValueAbsent,
    Registered,
}

/// Paper `net.minecraft.world.entity.ai.memory.MemoryModuleType` (all 115 built-in constants).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MemoryModuleType {
    Dummy,
    Home,
    JobSite,
    PotentialJobSite,
    MeetingPoint,
    SecondaryJobSite,
    NearestLivingEntities,
    NearestVisibleLivingEntities,
    VisibleVillagerBabies,
    NearestPlayers,
    NearestVisiblePlayer,
    NearestVisibleAttackablePlayer,
    NearestVisibleAttackablePlayers,
    WalkTarget,
    LookTarget,
    AttackTarget,
    AttackCoolingDown,
    InteractionTarget,
    BreedTarget,
    RideTarget,
    Path,
    DoorsToClose,
    NearestBed,
    HurtBy,
    HurtByEntity,
    AvoidTarget,
    NearestHostile,
    NearestAttackable,
    HidingPlace,
    HeardBellTime,
    CantReachWalkTargetSince,
    GolemDetectedRecently,
    DangerDetectedRecently,
    LastSlept,
    LastWoken,
    LastWorkedAtPoi,
    NearestVisibleAdult,
    NearestVisibleWantedItem,
    NearestVisibleNemesis,
    PlayDeadTicks,
    TemptingPlayer,
    TemptationCooldownTicks,
    GazeCooldownTicks,
    LongJumpCooldownTicks,
    LongJumpMidJump,
    HasHuntingCooldown,
    RamCooldownTicks,
    RamTarget,
    IsInWater,
    IsPregnant,
    IsPanicking,
    UnreachableTongueTargets,
    VisitedBlockPositions,
    UnreachableTransportBlockPositions,
    TransportItemsCooldownTicks,
    ChargeCooldownTicks,
    AttackTargetCooldown,
    SpearFleeingTime,
    SpearFleeingPosition,
    SpearChargePosition,
    SpearEngageTime,
    SpearStatus,
    AngryAt,
    UniversalAnger,
    AdmiringItem,
    TimeTryingToReachAdmireItem,
    DisableWalkToAdmireItem,
    AdmiringDisabled,
    HuntedRecently,
    CelebrateLocation,
    Dancing,
    NearestVisibleHuntableHoglin,
    NearestVisibleBabyHoglin,
    NearestTargetablePlayerNotWearingGold,
    NearbyAdultPiglins,
    NearestVisibleAdultPiglins,
    NearestVisibleAdultHoglins,
    NearestVisibleAdultPiglin,
    NearestVisibleZombified,
    VisibleAdultPiglinCount,
    VisibleAdultHoglinCount,
    NearestPlayerHoldingWantedItem,
    AteRecently,
    NearestRepellent,
    Pacified,
    RoarTarget,
    DisturbanceLocation,
    RecentProjectile,
    IsSniffing,
    IsEmerging,
    RoarSoundDelay,
    DigCooldown,
    RoarSoundCooldown,
    SniffCooldown,
    TouchCooldown,
    VibrationCooldown,
    SonicBoomCooldown,
    SonicBoomSoundCooldown,
    SonicBoomSoundDelay,
    LikedPlayer,
    LikedNoteblockPosition,
    LikedNoteblockCooldownTicks,
    ItemPickupCooldownTicks,
    SnifferExploredPositions,
    SnifferSniffingTarget,
    SnifferDigging,
    SnifferHappy,
    BreezeJumpCooldown,
    BreezeShoot,
    BreezeShootCharging,
    BreezeShootRecovering,
    BreezeShootCooldown,
    BreezeJumpInhaling,
    BreezeJumpTarget,
    BreezeLeavingWater,
}

/// NBT wire shape used for Paper `MemoryModuleType` values whose codec is present.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryCodecKind {
    Unit,
    Bool,
    Int,
    Long,
    Uuid,
    BlockPos,
    GlobalPos,
    GlobalPosList,
}

impl MemoryModuleType {
    pub const ALL: [Self; 115] = [
        Self::Dummy,
        Self::Home,
        Self::JobSite,
        Self::PotentialJobSite,
        Self::MeetingPoint,
        Self::SecondaryJobSite,
        Self::NearestLivingEntities,
        Self::NearestVisibleLivingEntities,
        Self::VisibleVillagerBabies,
        Self::NearestPlayers,
        Self::NearestVisiblePlayer,
        Self::NearestVisibleAttackablePlayer,
        Self::NearestVisibleAttackablePlayers,
        Self::WalkTarget,
        Self::LookTarget,
        Self::AttackTarget,
        Self::AttackCoolingDown,
        Self::InteractionTarget,
        Self::BreedTarget,
        Self::RideTarget,
        Self::Path,
        Self::DoorsToClose,
        Self::NearestBed,
        Self::HurtBy,
        Self::HurtByEntity,
        Self::AvoidTarget,
        Self::NearestHostile,
        Self::NearestAttackable,
        Self::HidingPlace,
        Self::HeardBellTime,
        Self::CantReachWalkTargetSince,
        Self::GolemDetectedRecently,
        Self::DangerDetectedRecently,
        Self::LastSlept,
        Self::LastWoken,
        Self::LastWorkedAtPoi,
        Self::NearestVisibleAdult,
        Self::NearestVisibleWantedItem,
        Self::NearestVisibleNemesis,
        Self::PlayDeadTicks,
        Self::TemptingPlayer,
        Self::TemptationCooldownTicks,
        Self::GazeCooldownTicks,
        Self::LongJumpCooldownTicks,
        Self::LongJumpMidJump,
        Self::HasHuntingCooldown,
        Self::RamCooldownTicks,
        Self::RamTarget,
        Self::IsInWater,
        Self::IsPregnant,
        Self::IsPanicking,
        Self::UnreachableTongueTargets,
        Self::VisitedBlockPositions,
        Self::UnreachableTransportBlockPositions,
        Self::TransportItemsCooldownTicks,
        Self::ChargeCooldownTicks,
        Self::AttackTargetCooldown,
        Self::SpearFleeingTime,
        Self::SpearFleeingPosition,
        Self::SpearChargePosition,
        Self::SpearEngageTime,
        Self::SpearStatus,
        Self::AngryAt,
        Self::UniversalAnger,
        Self::AdmiringItem,
        Self::TimeTryingToReachAdmireItem,
        Self::DisableWalkToAdmireItem,
        Self::AdmiringDisabled,
        Self::HuntedRecently,
        Self::CelebrateLocation,
        Self::Dancing,
        Self::NearestVisibleHuntableHoglin,
        Self::NearestVisibleBabyHoglin,
        Self::NearestTargetablePlayerNotWearingGold,
        Self::NearbyAdultPiglins,
        Self::NearestVisibleAdultPiglins,
        Self::NearestVisibleAdultHoglins,
        Self::NearestVisibleAdultPiglin,
        Self::NearestVisibleZombified,
        Self::VisibleAdultPiglinCount,
        Self::VisibleAdultHoglinCount,
        Self::NearestPlayerHoldingWantedItem,
        Self::AteRecently,
        Self::NearestRepellent,
        Self::Pacified,
        Self::RoarTarget,
        Self::DisturbanceLocation,
        Self::RecentProjectile,
        Self::IsSniffing,
        Self::IsEmerging,
        Self::RoarSoundDelay,
        Self::DigCooldown,
        Self::RoarSoundCooldown,
        Self::SniffCooldown,
        Self::TouchCooldown,
        Self::VibrationCooldown,
        Self::SonicBoomCooldown,
        Self::SonicBoomSoundCooldown,
        Self::SonicBoomSoundDelay,
        Self::LikedPlayer,
        Self::LikedNoteblockPosition,
        Self::LikedNoteblockCooldownTicks,
        Self::ItemPickupCooldownTicks,
        Self::SnifferExploredPositions,
        Self::SnifferSniffingTarget,
        Self::SnifferDigging,
        Self::SnifferHappy,
        Self::BreezeJumpCooldown,
        Self::BreezeShoot,
        Self::BreezeShootCharging,
        Self::BreezeShootRecovering,
        Self::BreezeShootCooldown,
        Self::BreezeJumpInhaling,
        Self::BreezeJumpTarget,
        Self::BreezeLeavingWater,
    ];

    /// Namespaced Paper registry ID (`BuiltInRegistries.MEMORY_MODULE_TYPE`).
    pub const fn name(self) -> &'static str {
        match self {
            Self::Dummy => "minecraft:dummy",
            Self::Home => "minecraft:home",
            Self::JobSite => "minecraft:job_site",
            Self::PotentialJobSite => "minecraft:potential_job_site",
            Self::MeetingPoint => "minecraft:meeting_point",
            Self::SecondaryJobSite => "minecraft:secondary_job_site",
            Self::NearestLivingEntities => "minecraft:mobs",
            Self::NearestVisibleLivingEntities => "minecraft:visible_mobs",
            Self::VisibleVillagerBabies => "minecraft:visible_villager_babies",
            Self::NearestPlayers => "minecraft:nearest_players",
            Self::NearestVisiblePlayer => "minecraft:nearest_visible_player",
            Self::NearestVisibleAttackablePlayer => "minecraft:nearest_visible_targetable_player",
            Self::NearestVisibleAttackablePlayers => "minecraft:nearest_visible_targetable_players",
            Self::WalkTarget => "minecraft:walk_target",
            Self::LookTarget => "minecraft:look_target",
            Self::AttackTarget => "minecraft:attack_target",
            Self::AttackCoolingDown => "minecraft:attack_cooling_down",
            Self::InteractionTarget => "minecraft:interaction_target",
            Self::BreedTarget => "minecraft:breed_target",
            Self::RideTarget => "minecraft:ride_target",
            Self::Path => "minecraft:path",
            Self::DoorsToClose => "minecraft:doors_to_close",
            Self::NearestBed => "minecraft:nearest_bed",
            Self::HurtBy => "minecraft:hurt_by",
            Self::HurtByEntity => "minecraft:hurt_by_entity",
            Self::AvoidTarget => "minecraft:avoid_target",
            Self::NearestHostile => "minecraft:nearest_hostile",
            Self::NearestAttackable => "minecraft:nearest_attackable",
            Self::HidingPlace => "minecraft:hiding_place",
            Self::HeardBellTime => "minecraft:heard_bell_time",
            Self::CantReachWalkTargetSince => "minecraft:cant_reach_walk_target_since",
            Self::GolemDetectedRecently => "minecraft:golem_detected_recently",
            Self::DangerDetectedRecently => "minecraft:danger_detected_recently",
            Self::LastSlept => "minecraft:last_slept",
            Self::LastWoken => "minecraft:last_woken",
            Self::LastWorkedAtPoi => "minecraft:last_worked_at_poi",
            Self::NearestVisibleAdult => "minecraft:nearest_visible_adult",
            Self::NearestVisibleWantedItem => "minecraft:nearest_visible_wanted_item",
            Self::NearestVisibleNemesis => "minecraft:nearest_visible_nemesis",
            Self::PlayDeadTicks => "minecraft:play_dead_ticks",
            Self::TemptingPlayer => "minecraft:tempting_player",
            Self::TemptationCooldownTicks => "minecraft:temptation_cooldown_ticks",
            Self::GazeCooldownTicks => "minecraft:gaze_cooldown_ticks",
            Self::LongJumpCooldownTicks => "minecraft:long_jump_cooling_down",
            Self::LongJumpMidJump => "minecraft:long_jump_mid_jump",
            Self::HasHuntingCooldown => "minecraft:has_hunting_cooldown",
            Self::RamCooldownTicks => "minecraft:ram_cooldown_ticks",
            Self::RamTarget => "minecraft:ram_target",
            Self::IsInWater => "minecraft:is_in_water",
            Self::IsPregnant => "minecraft:is_pregnant",
            Self::IsPanicking => "minecraft:is_panicking",
            Self::UnreachableTongueTargets => "minecraft:unreachable_tongue_targets",
            Self::VisitedBlockPositions => "minecraft:visited_block_positions",
            Self::UnreachableTransportBlockPositions => {
                "minecraft:unreachable_transport_block_positions"
            }
            Self::TransportItemsCooldownTicks => "minecraft:transport_items_cooldown_ticks",
            Self::ChargeCooldownTicks => "minecraft:charge_cooldown_ticks",
            Self::AttackTargetCooldown => "minecraft:attack_target_cooldown",
            Self::SpearFleeingTime => "minecraft:spear_fleeing_time",
            Self::SpearFleeingPosition => "minecraft:spear_fleeing_position",
            Self::SpearChargePosition => "minecraft:spear_charge_position",
            Self::SpearEngageTime => "minecraft:spear_engage_time",
            Self::SpearStatus => "minecraft:spear_status",
            Self::AngryAt => "minecraft:angry_at",
            Self::UniversalAnger => "minecraft:universal_anger",
            Self::AdmiringItem => "minecraft:admiring_item",
            Self::TimeTryingToReachAdmireItem => "minecraft:time_trying_to_reach_admire_item",
            Self::DisableWalkToAdmireItem => "minecraft:disable_walk_to_admire_item",
            Self::AdmiringDisabled => "minecraft:admiring_disabled",
            Self::HuntedRecently => "minecraft:hunted_recently",
            Self::CelebrateLocation => "minecraft:celebrate_location",
            Self::Dancing => "minecraft:dancing",
            Self::NearestVisibleHuntableHoglin => "minecraft:nearest_visible_huntable_hoglin",
            Self::NearestVisibleBabyHoglin => "minecraft:nearest_visible_baby_hoglin",
            Self::NearestTargetablePlayerNotWearingGold => {
                "minecraft:nearest_targetable_player_not_wearing_gold"
            }
            Self::NearbyAdultPiglins => "minecraft:nearby_adult_piglins",
            Self::NearestVisibleAdultPiglins => "minecraft:nearest_visible_adult_piglins",
            Self::NearestVisibleAdultHoglins => "minecraft:nearest_visible_adult_hoglins",
            Self::NearestVisibleAdultPiglin => "minecraft:nearest_visible_adult_piglin",
            Self::NearestVisibleZombified => "minecraft:nearest_visible_zombified",
            Self::VisibleAdultPiglinCount => "minecraft:visible_adult_piglin_count",
            Self::VisibleAdultHoglinCount => "minecraft:visible_adult_hoglin_count",
            Self::NearestPlayerHoldingWantedItem => "minecraft:nearest_player_holding_wanted_item",
            Self::AteRecently => "minecraft:ate_recently",
            Self::NearestRepellent => "minecraft:nearest_repellent",
            Self::Pacified => "minecraft:pacified",
            Self::RoarTarget => "minecraft:roar_target",
            Self::DisturbanceLocation => "minecraft:disturbance_location",
            Self::RecentProjectile => "minecraft:recent_projectile",
            Self::IsSniffing => "minecraft:is_sniffing",
            Self::IsEmerging => "minecraft:is_emerging",
            Self::RoarSoundDelay => "minecraft:roar_sound_delay",
            Self::DigCooldown => "minecraft:dig_cooldown",
            Self::RoarSoundCooldown => "minecraft:roar_sound_cooldown",
            Self::SniffCooldown => "minecraft:sniff_cooldown",
            Self::TouchCooldown => "minecraft:touch_cooldown",
            Self::VibrationCooldown => "minecraft:vibration_cooldown",
            Self::SonicBoomCooldown => "minecraft:sonic_boom_cooldown",
            Self::SonicBoomSoundCooldown => "minecraft:sonic_boom_sound_cooldown",
            Self::SonicBoomSoundDelay => "minecraft:sonic_boom_sound_delay",
            Self::LikedPlayer => "minecraft:liked_player",
            Self::LikedNoteblockPosition => "minecraft:liked_noteblock",
            Self::LikedNoteblockCooldownTicks => "minecraft:liked_noteblock_cooldown_ticks",
            Self::ItemPickupCooldownTicks => "minecraft:item_pickup_cooldown_ticks",
            Self::SnifferExploredPositions => "minecraft:sniffer_explored_positions",
            Self::SnifferSniffingTarget => "minecraft:sniffer_sniffing_target",
            Self::SnifferDigging => "minecraft:sniffer_digging",
            Self::SnifferHappy => "minecraft:sniffer_happy",
            Self::BreezeJumpCooldown => "minecraft:breeze_jump_cooldown",
            Self::BreezeShoot => "minecraft:breeze_shoot",
            Self::BreezeShootCharging => "minecraft:breeze_shoot_charging",
            Self::BreezeShootRecovering => "minecraft:breeze_shoot_recover",
            Self::BreezeShootCooldown => "minecraft:breeze_shoot_cooldown",
            Self::BreezeJumpInhaling => "minecraft:breeze_jump_inhaling",
            Self::BreezeJumpTarget => "minecraft:breeze_jump_target",
            Self::BreezeLeavingWater => "minecraft:breeze_leaving_water",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        let normalized = if name.contains(':') {
            name.to_owned()
        } else {
            format!("minecraft:{name}")
        };
        Self::ALL.into_iter().find(|m| m.name() == normalized)
    }

    /// Paper `MemoryModuleType.getCodec()` classification (`None` for transient memories).
    pub const fn codec_kind(self) -> Option<MemoryCodecKind> {
        use MemoryCodecKind::*;
        match self {
            Self::Home
            | Self::JobSite
            | Self::PotentialJobSite
            | Self::MeetingPoint
            | Self::LikedNoteblockPosition => Some(GlobalPos),
            Self::VisitedBlockPositions
            | Self::UnreachableTransportBlockPositions
            | Self::SnifferExploredPositions => Some(GlobalPosList),
            Self::GolemDetectedRecently
            | Self::DangerDetectedRecently
            | Self::HasHuntingCooldown
            | Self::IsPanicking
            | Self::UniversalAnger
            | Self::AdmiringItem
            | Self::AdmiringDisabled
            | Self::HuntedRecently => Some(Bool),
            Self::LastSlept | Self::LastWoken | Self::LastWorkedAtPoi => Some(Long),
            Self::PlayDeadTicks
            | Self::TemptationCooldownTicks
            | Self::GazeCooldownTicks
            | Self::LongJumpCooldownTicks
            | Self::RamCooldownTicks
            | Self::ChargeCooldownTicks
            | Self::AttackTargetCooldown
            | Self::LikedNoteblockCooldownTicks
            | Self::ItemPickupCooldownTicks => Some(Int),
            Self::AngryAt | Self::LikedPlayer => Some(Uuid),
            Self::BreezeJumpTarget => Some(BlockPos),
            Self::IsInWater
            | Self::IsPregnant
            | Self::RecentProjectile
            | Self::IsSniffing
            | Self::IsEmerging
            | Self::RoarSoundDelay
            | Self::DigCooldown
            | Self::RoarSoundCooldown
            | Self::SniffCooldown
            | Self::TouchCooldown
            | Self::VibrationCooldown
            | Self::SonicBoomCooldown
            | Self::SonicBoomSoundCooldown
            | Self::SonicBoomSoundDelay
            | Self::BreezeJumpCooldown
            | Self::BreezeShoot
            | Self::BreezeShootCharging
            | Self::BreezeShootRecovering
            | Self::BreezeShootCooldown
            | Self::BreezeJumpInhaling
            | Self::BreezeLeavingWater => Some(Unit),
            _ => None,
        }
    }

    /// Paper `MemoryModuleType.canSerialize()`.
    #[inline]
    pub const fn can_serialize(self) -> bool {
        self.codec_kind().is_some()
    }
}

/// Paper `net.minecraft.world.entity.ai.sensing.SensorType` (all 24 built-in sensors).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SensorType {
    Dummy,
    NearestItems,
    NearestLivingEntities,
    NearestPlayers,
    NearestBed,
    HurtBy,
    VillagerHostiles,
    VillagerBabies,
    SecondaryPois,
    GolemDetected,
    ArmadilloScareDetected,
    PiglinSpecificSensor,
    PiglinBruteSpecificSensor,
    HoglinSpecificSensor,
    NearestAdult,
    NearestAdultAnyType,
    AxolotlAttackables,
    FoodTemptations,
    FrogTemptations,
    NautilusTemptations,
    FrogAttackables,
    IsInWater,
    WardenEntitySensor,
    BreezeAttackEntitySensor,
}

impl SensorType {
    pub const ALL: [Self; 24] = [
        Self::Dummy,
        Self::NearestItems,
        Self::NearestLivingEntities,
        Self::NearestPlayers,
        Self::NearestBed,
        Self::HurtBy,
        Self::VillagerHostiles,
        Self::VillagerBabies,
        Self::SecondaryPois,
        Self::GolemDetected,
        Self::ArmadilloScareDetected,
        Self::PiglinSpecificSensor,
        Self::PiglinBruteSpecificSensor,
        Self::HoglinSpecificSensor,
        Self::NearestAdult,
        Self::NearestAdultAnyType,
        Self::AxolotlAttackables,
        Self::FoodTemptations,
        Self::FrogTemptations,
        Self::NautilusTemptations,
        Self::FrogAttackables,
        Self::IsInWater,
        Self::WardenEntitySensor,
        Self::BreezeAttackEntitySensor,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Dummy => "minecraft:dummy",
            Self::NearestItems => "minecraft:nearest_items",
            Self::NearestLivingEntities => "minecraft:nearest_living_entities",
            Self::NearestPlayers => "minecraft:nearest_players",
            Self::NearestBed => "minecraft:nearest_bed",
            Self::HurtBy => "minecraft:hurt_by",
            Self::VillagerHostiles => "minecraft:villager_hostiles",
            Self::VillagerBabies => "minecraft:villager_babies",
            Self::SecondaryPois => "minecraft:secondary_pois",
            Self::GolemDetected => "minecraft:golem_detected",
            Self::ArmadilloScareDetected => "minecraft:armadillo_scare_detected",
            Self::PiglinSpecificSensor => "minecraft:piglin_specific_sensor",
            Self::PiglinBruteSpecificSensor => "minecraft:piglin_brute_specific_sensor",
            Self::HoglinSpecificSensor => "minecraft:hoglin_specific_sensor",
            Self::NearestAdult => "minecraft:nearest_adult",
            Self::NearestAdultAnyType => "minecraft:nearest_adult_any_type",
            Self::AxolotlAttackables => "minecraft:axolotl_attackables",
            Self::FoodTemptations => "minecraft:food_temptations",
            Self::FrogTemptations => "minecraft:frog_temptations",
            Self::NautilusTemptations => "minecraft:nautilus_temptations",
            Self::FrogAttackables => "minecraft:frog_attackables",
            Self::IsInWater => "minecraft:is_in_water",
            Self::WardenEntitySensor => "minecraft:warden_entity_sensor",
            Self::BreezeAttackEntitySensor => "minecraft:breeze_attack_entity_sensor",
        }
    }

    /// Paper `Sensor.scanRate` for each built-in sensor (default 20 ticks).
    pub const fn scan_rate(self) -> i32 {
        match self {
            Self::ArmadilloScareDetected => 5,
            Self::SecondaryPois => 40,
            Self::GolemDetected => 200,
            _ => 20,
        }
    }

    /// Paper `Sensor.requires()` memory registrations automatically registered in `Brain` ctor.
    pub const fn required_memories(self) -> &'static [MemoryModuleType] {
        use MemoryModuleType::*;
        match self {
            Self::Dummy => &[],
            Self::NearestItems => &[NearestVisibleWantedItem],
            Self::NearestLivingEntities => &[NearestLivingEntities, NearestVisibleLivingEntities],
            Self::NearestPlayers => &[
                NearestPlayers,
                NearestVisiblePlayer,
                NearestVisibleAttackablePlayer,
                NearestVisibleAttackablePlayers,
            ],
            Self::NearestBed => &[NearestBed],
            Self::HurtBy => &[HurtBy, HurtByEntity],
            Self::VillagerHostiles => &[NearestHostile],
            Self::VillagerBabies => &[VisibleVillagerBabies],
            Self::SecondaryPois => &[SecondaryJobSite],
            Self::GolemDetected => &[NearestLivingEntities, GolemDetectedRecently],
            Self::ArmadilloScareDetected => &[DangerDetectedRecently],
            Self::FrogTemptations | Self::FoodTemptations | Self::NautilusTemptations => {
                &[TemptingPlayer]
            }
            Self::FrogAttackables => &[NearestAttackable, UnreachableTongueTargets],
            Self::AxolotlAttackables => &[NearestAttackable],
            Self::IsInWater => &[IsInWater],
            Self::NearestAdult | Self::NearestAdultAnyType => &[NearestVisibleAdult],
            _ => &[],
        }
    }
}

/// Paper `Sensor` runtime state (`scanRate` + countdown `timeToTick`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SensorInstance {
    pub kind: SensorType,
    pub scan_rate: i32,
    pub time_to_tick: i64,
}

impl SensorInstance {
    pub fn new(kind: SensorType) -> Self {
        Self {
            kind,
            scan_rate: kind.scan_rate(),
            time_to_tick: 0,
        }
    }

    /// Paper `Sensor.randomlyDelayStart(randomSource)`: sets `timeToTick = random.nextInt(scanRate)`.
    pub fn randomly_delay_start(&mut self, random: &mut LegacyRandomSource) {
        self.time_to_tick = i64::from(random.next_u32_bounded(self.scan_rate.max(1) as u32));
    }

    /// Paper `Sensor.tick`: decrements `timeToTick` first; fires when `<= 0` and resets to `scan_rate`.
    pub fn tick_due(&mut self) -> bool {
        self.time_to_tick -= 1;
        if self.time_to_tick <= 0 {
            self.time_to_tick = i64::from(self.scan_rate);
            true
        } else {
            false
        }
    }
}

/// Paper `net.minecraft.core.GlobalPos`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GlobalPos {
    pub dimension: String,
    pub pos: BlockPos,
}

impl GlobalPos {
    pub fn new(dimension: impl Into<String>, pos: BlockPos) -> Self {
        Self {
            dimension: dimension.into(),
            pos,
        }
    }

    pub fn to_nbt(&self) -> NbtCompound {
        let mut c = NbtCompound::new();
        c.insert("dimension", NbtTag::String(self.dimension.clone()));
        c.insert(
            "pos",
            NbtTag::IntArray(vec![self.pos.x, self.pos.y, self.pos.z]),
        );
        c
    }

    pub fn from_nbt(c: &NbtCompound) -> Option<Self> {
        let dimension = c.get_string("dimension")?.to_owned();
        let NbtTag::IntArray(coords) = c.get("pos")? else {
            return None;
        };
        if coords.len() != 3 {
            return None;
        }
        Some(Self {
            dimension,
            pos: BlockPos::new(coords[0], coords[1], coords[2]),
        })
    }
}

/// Paper `PositionTracker` (`BlockPosTracker` / `EntityTracker`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BrainPositionTarget {
    Block(BlockPos),
    Pos(Vec3),
    Entity { id: EntityId, track_eye: bool },
}

/// Paper `net.minecraft.world.entity.ai.memory.WalkTarget`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrainWalkTarget {
    pub target: BrainPositionTarget,
    pub speed_modifier: f32,
    pub close_enough_dist: i32,
}

/// Typed value held inside a [`MemorySlot`].
#[derive(Debug, Clone, PartialEq)]
pub enum MemoryValue {
    Unit,
    Bool(bool),
    Int(i32),
    Long(i64),
    Uuid(Uuid),
    UuidList(Vec<Uuid>),
    BlockPos(BlockPos),
    GlobalPos(GlobalPos),
    GlobalPosList(Vec<GlobalPos>),
    Vec3(Vec3),
    Entity(EntityId),
    EntityList(Vec<EntityId>),
    WalkTarget(BrainWalkTarget),
    LookTarget(BrainPositionTarget),
    PathPresent,
}

impl MemoryValue {
    /// Paper `Brain.isEmptyCollection`: empty lists clear the slot rather than storing empty collections.
    pub fn is_empty_collection(&self) -> bool {
        match self {
            Self::UuidList(v) => v.is_empty(),
            Self::GlobalPosList(v) => v.is_empty(),
            Self::EntityList(v) => v.is_empty(),
            _ => false,
        }
    }

    pub fn to_nbt(&self, codec: MemoryCodecKind) -> Option<NbtTag> {
        match (codec, self) {
            (MemoryCodecKind::Unit, Self::Unit) => Some(NbtTag::Compound(NbtCompound::new())),
            (MemoryCodecKind::Bool, Self::Bool(b)) => Some(NbtTag::Byte(i8::from(*b))),
            (MemoryCodecKind::Int, Self::Int(i)) => Some(NbtTag::Int(*i)),
            (MemoryCodecKind::Long, Self::Long(l)) => Some(NbtTag::Long(*l)),
            (MemoryCodecKind::Uuid, Self::Uuid(u)) => Some(NbtTag::IntArray(uuid_to_int_array(*u))),
            (MemoryCodecKind::BlockPos, Self::BlockPos(p)) => {
                Some(NbtTag::IntArray(vec![p.x, p.y, p.z]))
            }
            (MemoryCodecKind::GlobalPos, Self::GlobalPos(gp)) => {
                Some(NbtTag::Compound(gp.to_nbt()))
            }
            (MemoryCodecKind::GlobalPosList, Self::GlobalPosList(list)) => Some(NbtTag::List(
                list.iter()
                    .map(|gp| NbtTag::Compound(gp.to_nbt()))
                    .collect(),
            )),
            _ => None,
        }
    }

    pub fn from_nbt(codec: MemoryCodecKind, tag: &NbtTag) -> Option<Self> {
        match (codec, tag) {
            (MemoryCodecKind::Unit, NbtTag::Compound(_)) => Some(Self::Unit),
            (MemoryCodecKind::Bool, NbtTag::Byte(b)) => Some(Self::Bool(*b != 0)),
            (MemoryCodecKind::Int, NbtTag::Int(i)) => Some(Self::Int(*i)),
            (MemoryCodecKind::Long, NbtTag::Long(l)) => Some(Self::Long(*l)),
            (MemoryCodecKind::Long, NbtTag::Int(i)) => Some(Self::Long(i64::from(*i))),
            (MemoryCodecKind::Uuid, NbtTag::IntArray(v)) => uuid_from_int_array(v).map(Self::Uuid),
            (MemoryCodecKind::BlockPos, NbtTag::IntArray(v)) if v.len() == 3 => {
                Some(Self::BlockPos(BlockPos::new(v[0], v[1], v[2])))
            }
            (MemoryCodecKind::GlobalPos, NbtTag::Compound(c)) => {
                GlobalPos::from_nbt(c).map(Self::GlobalPos)
            }
            (MemoryCodecKind::GlobalPosList, NbtTag::List(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    if let NbtTag::Compound(c) = item
                        && let Some(gp) = GlobalPos::from_nbt(c)
                    {
                        out.push(gp);
                    }
                }
                Some(Self::GlobalPosList(out))
            }
            _ => None,
        }
    }
}

/// Paper `net.minecraft.world.entity.ai.memory.MemorySlot`.
#[derive(Debug, Clone, PartialEq)]
pub struct MemorySlot {
    pub value: Option<MemoryValue>,
    pub time_to_live: i64,
}

impl MemorySlot {
    pub const NEVER_EXPIRE: i64 = i64::MAX;

    pub const fn empty() -> Self {
        Self {
            value: None,
            time_to_live: Self::NEVER_EXPIRE,
        }
    }

    /// Paper `MemorySlot.tick()`: clears when `timeToLive <= 0`, else decrements by 1.
    pub fn tick(&mut self) {
        if self.has_value() && self.can_expire() {
            if self.has_expired() {
                self.clear();
            } else {
                self.time_to_live -= 1;
            }
        }
    }

    pub fn set(&mut self, value: MemoryValue) {
        self.set_with_ttl(value, Self::NEVER_EXPIRE);
    }

    pub fn set_with_ttl(&mut self, value: MemoryValue, time_to_live: i64) {
        self.value = Some(value);
        self.time_to_live = time_to_live;
    }

    pub fn clear(&mut self) {
        self.value = None;
        self.time_to_live = Self::NEVER_EXPIRE;
    }

    #[inline]
    pub fn has_value(&self) -> bool {
        self.value.is_some()
    }

    #[inline]
    pub fn can_expire(&self) -> bool {
        self.time_to_live != Self::NEVER_EXPIRE
    }

    #[inline]
    pub fn has_expired(&self) -> bool {
        self.time_to_live <= 0
    }
}

/// Paper 26.3 `Timelines.VILLAGER_SCHEDULE` (`EnvironmentAttributes.VILLAGER_ACTIVITY` &
/// `BABY_VILLAGER_ACTIVITY`, 24,000-tick Overworld clock period).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrainSchedule {
    VillagerActivity,
    BabyVillagerActivity,
}

impl BrainSchedule {
    /// Evaluates the Paper 26.3 timeline keyframe at `day_time` (mod 24,000).
    pub const fn activity_at(self, day_time: i64) -> Activity {
        let t = day_time.rem_euclid(24_000);
        match self {
            Self::VillagerActivity => {
                if t < 10 {
                    Activity::Rest
                } else if t < 2_000 {
                    Activity::Idle
                } else if t < 9_000 {
                    Activity::Work
                } else if t < 11_000 {
                    Activity::Meet
                } else if t < 12_000 {
                    Activity::Idle
                } else {
                    Activity::Rest
                }
            }
            Self::BabyVillagerActivity => {
                if t < 10 {
                    Activity::Rest
                } else if t < 3_000 {
                    Activity::Idle
                } else if t < 6_000 {
                    Activity::Play
                } else if t < 10_000 {
                    Activity::Idle
                } else if t < 12_000 {
                    Activity::Play
                } else {
                    Activity::Rest
                }
            }
        }
    }
}

/// ECS component holding a Brain-driven mob's registered typed memories, sensors, activities,
/// and schedule state (`net.minecraft.world.entity.ai.Brain`).
#[derive(Debug, Clone)]
pub struct MobBrain {
    pub memories: HashMap<MemoryModuleType, MemorySlot>,
    pub sensors: Vec<SensorInstance>,
    pub schedule: Option<BrainSchedule>,
    pub core_activities: Vec<Activity>,
    pub active_activities: Vec<Activity>,
    pub default_activity: Activity,
    pub activity_requirements: HashMap<Activity, Vec<(MemoryModuleType, MemoryStatus)>>,
    pub activity_erase_on_stop: HashMap<Activity, Vec<MemoryModuleType>>,
    pub last_schedule_update: i64,
}

impl Default for MobBrain {
    fn default() -> Self {
        Self {
            memories: HashMap::new(),
            sensors: Vec::new(),
            schedule: None,
            core_activities: vec![Activity::Core],
            active_activities: vec![Activity::Core, Activity::Idle],
            default_activity: Activity::Idle,
            activity_requirements: HashMap::new(),
            activity_erase_on_stop: HashMap::new(),
            last_schedule_update: -9999,
        }
    }
}

impl MobBrain {
    pub const SCHEDULE_UPDATE_DELAY: i64 = 20;

    /// Registers a memory module slot if absent (empty, never-expiring).
    pub fn register_memory(&mut self, ty: MemoryModuleType) {
        self.memories.entry(ty).or_insert_with(MemorySlot::empty);
    }

    /// Registers a sensor, automatically registering all memories in `sensor.requires()`,
    /// and optionally applying Paper's `randomlyDelayStart`.
    pub fn add_sensor(&mut self, kind: SensorType, random: Option<&mut LegacyRandomSource>) {
        let mut instance = SensorInstance::new(kind);
        if let Some(rng) = random {
            instance.randomly_delay_start(rng);
        }
        for &req in kind.required_memories() {
            self.register_memory(req);
        }
        self.sensors.push(instance);
    }

    /// Registers an activity's entry conditions and exit-erased memories.
    pub fn register_activity(
        &mut self,
        activity: Activity,
        conditions: Vec<(MemoryModuleType, MemoryStatus)>,
        erase_on_stop: Vec<MemoryModuleType>,
    ) {
        for &(m, _) in &conditions {
            self.register_memory(m);
        }
        for &m in &erase_on_stop {
            self.register_memory(m);
        }
        self.activity_requirements.insert(activity, conditions);
        if !erase_on_stop.is_empty() {
            self.activity_erase_on_stop.insert(activity, erase_on_stop);
        }
    }

    /// Paper `Brain.checkMemory`: distinguishes unregistered (always `false`), registered empty
    /// (`ValueAbsent` / `Registered`), and present (`ValuePresent` / `Registered`).
    pub fn check_memory(&self, ty: MemoryModuleType, status: MemoryStatus) -> bool {
        let Some(slot) = self.memories.get(&ty) else {
            return false;
        };
        match status {
            MemoryStatus::Registered => true,
            MemoryStatus::ValuePresent => slot.has_value(),
            MemoryStatus::ValueAbsent => !slot.has_value(),
        }
    }

    #[inline]
    pub fn is_registered(&self, ty: MemoryModuleType) -> bool {
        self.memories.contains_key(&ty)
    }

    #[inline]
    pub fn has_memory_value(&self, ty: MemoryModuleType) -> bool {
        self.check_memory(ty, MemoryStatus::ValuePresent)
    }

    pub fn get_memory(&self, ty: MemoryModuleType) -> Option<&MemoryValue> {
        self.memories.get(&ty)?.value.as_ref()
    }

    pub fn time_until_expiry(&self, ty: MemoryModuleType) -> Option<i64> {
        self.memories.get(&ty).map(|s| s.time_to_live)
    }

    /// Paper `Brain.setMemoryInternal(type, value)`: ignores unregistered memories; clears on empty collections.
    pub fn set_memory(&mut self, ty: MemoryModuleType, value: MemoryValue) {
        if let Some(slot) = self.memories.get_mut(&ty) {
            if value.is_empty_collection() {
                slot.clear();
            } else {
                slot.set(value);
            }
        }
    }

    /// Paper `Brain.setMemoryWithExpiry(type, value, ttl)`.
    pub fn set_memory_with_expiry(&mut self, ty: MemoryModuleType, value: MemoryValue, ttl: i64) {
        if let Some(slot) = self.memories.get_mut(&ty) {
            if value.is_empty_collection() {
                slot.clear();
            } else {
                slot.set_with_ttl(value, ttl);
            }
        }
    }

    pub fn erase_memory(&mut self, ty: MemoryModuleType) {
        if let Some(slot) = self.memories.get_mut(&ty) {
            slot.clear();
        }
    }

    pub fn clear_memories(&mut self) {
        for slot in self.memories.values_mut() {
            slot.clear();
        }
    }

    /// Paper `Brain.forgetOutdatedMemories()`.
    pub fn forget_outdated_memories(&mut self) {
        for slot in self.memories.values_mut() {
            slot.tick();
        }
    }

    /// Purges dead, despawned, or cross-dimension entity references from all transient memory slots.
    pub fn purge_invalid_entities(&mut self, mut is_valid: impl FnMut(EntityId) -> bool) {
        for slot in self.memories.values_mut() {
            let clear_slot = match slot.value.as_mut() {
                Some(MemoryValue::Entity(id)) => !is_valid(*id),
                Some(MemoryValue::EntityList(ids)) => {
                    ids.retain(|&id| is_valid(id));
                    ids.is_empty()
                }
                Some(MemoryValue::WalkTarget(wt)) => {
                    matches!(wt.target, BrainPositionTarget::Entity { id, .. } if !is_valid(id))
                }
                Some(MemoryValue::LookTarget(BrainPositionTarget::Entity { id, .. })) => {
                    !is_valid(*id)
                }
                _ => false,
            };
            if clear_slot {
                slot.clear();
            }
        }
    }

    pub fn is_active(&self, activity: Activity) -> bool {
        self.active_activities.contains(&activity)
    }

    pub fn active_non_core_activity(&self) -> Option<Activity> {
        self.active_activities
            .iter()
            .copied()
            .find(|a| !self.core_activities.contains(a))
    }

    pub fn activity_requirements_met(&self, activity: Activity) -> bool {
        let Some(reqs) = self.activity_requirements.get(&activity) else {
            return false;
        };
        reqs.iter()
            .all(|&(mem, status)| self.check_memory(mem, status))
    }

    pub fn use_default_activity(&mut self) {
        self.set_active_activity(self.default_activity);
    }

    pub fn set_active_activity_if_possible(&mut self, activity: Activity) {
        if self.activity_requirements_met(activity) {
            self.set_active_activity(activity);
        } else {
            self.use_default_activity();
        }
    }

    pub fn set_active_activity_to_first_valid(&mut self, candidates: &[Activity]) {
        for &activity in candidates {
            if self.activity_requirements_met(activity) {
                self.set_active_activity(activity);
                break;
            }
        }
    }

    /// Paper `Brain.setActiveActivity`: erases `memoriesToEraseWhenStopped` for all previously
    /// active activities != `activity`, then sets `activeActivities = coreActivities U {activity}`.
    pub fn set_active_activity(&mut self, activity: Activity) {
        if self.is_active(activity) {
            return;
        }
        let mut to_erase = Vec::new();
        for &old in &self.active_activities {
            if old != activity
                && let Some(mems) = self.activity_erase_on_stop.get(&old)
            {
                to_erase.extend_from_slice(mems);
            }
        }
        for mem in to_erase {
            self.erase_memory(mem);
        }
        self.active_activities.clear();
        for &core in &self.core_activities {
            if !self.active_activities.contains(&core) {
                self.active_activities.push(core);
            }
        }
        if !self.active_activities.contains(&activity) {
            self.active_activities.push(activity);
        }
    }

    /// Paper `Brain.updateActivityFromSchedule(environmentAttributes, gameTime, pos)`.
    pub fn update_activity_from_schedule(&mut self, day_time: i64, game_time: i64) {
        if game_time - self.last_schedule_update > Self::SCHEDULE_UPDATE_DELAY {
            self.last_schedule_update = game_time;
            let scheduled = self
                .schedule
                .map_or(Activity::Idle, |s| s.activity_at(day_time));
            if !self.is_active(scheduled) {
                self.set_active_activity_if_possible(scheduled);
            }
        }
    }

    /// Paper `Brain.pack()` -> NBT `Brain: { memories: { ... } }` encoding ONLY `canSerialize()` memories.
    pub fn to_nbt(&self) -> NbtCompound {
        let mut memories_tag = NbtCompound::new();
        let mut seen = HashSet::new();
        for (&ty, slot) in &self.memories {
            let Some(codec) = ty.codec_kind() else {
                continue;
            };
            let Some(val) = slot.value.as_ref() else {
                continue;
            };
            let Some(encoded_val) = val.to_nbt(codec) else {
                continue;
            };
            let mut entry = NbtCompound::new();
            entry.insert("value", encoded_val);
            if slot.can_expire() {
                entry.insert("ttl", NbtTag::Long(slot.time_to_live));
            }
            if seen.insert(ty) {
                memories_tag.insert(ty.name(), NbtTag::Compound(entry));
            }
        }
        let mut brain_tag = NbtCompound::new();
        brain_tag.insert("memories", NbtTag::Compound(memories_tag));
        brain_tag
    }

    /// Restores persisted `Brain.memories` entries from Paper NBT into registered slots.
    pub fn load_nbt(&mut self, brain_tag: &NbtCompound) {
        let Some(memories_tag) = brain_tag.get_compound("memories") else {
            return;
        };
        for (key, tag) in memories_tag.iter() {
            let Some(ty) = MemoryModuleType::from_name(key) else {
                continue;
            };
            let Some(codec) = ty.codec_kind() else {
                continue;
            };
            let NbtTag::Compound(entry) = tag else {
                continue;
            };
            let Some(raw_value) = entry.get("value") else {
                continue;
            };
            let Some(val) = MemoryValue::from_nbt(codec, raw_value) else {
                continue;
            };
            if let Some(ttl) = entry.get_long("ttl") {
                self.set_memory_with_expiry(ty, val, ttl);
            } else {
                self.set_memory(ty, val);
            }
        }
    }

    /// Constructs the Paper-registered memory/sensor/activity skeleton for Brain-driven species
    /// migrated in A3 (`Frog` and `Villager`).
    pub fn for_species(
        kind: MobKind,
        is_baby: bool,
        mut random: Option<&mut LegacyRandomSource>,
    ) -> Option<Self> {
        match kind {
            MobKind::Villager => {
                let mut brain = Self::default();
                for sensor in [
                    SensorType::NearestLivingEntities,
                    SensorType::NearestPlayers,
                    SensorType::NearestItems,
                    SensorType::NearestBed,
                    SensorType::HurtBy,
                    SensorType::VillagerHostiles,
                    SensorType::VillagerBabies,
                    SensorType::SecondaryPois,
                    SensorType::GolemDetected,
                ] {
                    brain.add_sensor(sensor, random.as_deref_mut());
                }
                for mem in [
                    MemoryModuleType::Home,
                    MemoryModuleType::JobSite,
                    MemoryModuleType::PotentialJobSite,
                    MemoryModuleType::MeetingPoint,
                    MemoryModuleType::WalkTarget,
                    MemoryModuleType::LookTarget,
                    MemoryModuleType::InteractionTarget,
                    MemoryModuleType::BreedTarget,
                    MemoryModuleType::Path,
                    MemoryModuleType::DoorsToClose,
                    MemoryModuleType::HidingPlace,
                    MemoryModuleType::HeardBellTime,
                    MemoryModuleType::CantReachWalkTargetSince,
                    MemoryModuleType::LastSlept,
                    MemoryModuleType::LastWoken,
                    MemoryModuleType::LastWorkedAtPoi,
                ] {
                    brain.register_memory(mem);
                }
                brain.register_activity(Activity::Core, vec![], vec![]);
                if is_baby {
                    brain.register_activity(Activity::Play, vec![], vec![]);
                } else {
                    brain.register_activity(
                        Activity::Work,
                        vec![(MemoryModuleType::JobSite, MemoryStatus::ValuePresent)],
                        vec![],
                    );
                }
                brain.register_activity(
                    Activity::Meet,
                    vec![(MemoryModuleType::MeetingPoint, MemoryStatus::ValuePresent)],
                    vec![],
                );
                brain.register_activity(Activity::Rest, vec![], vec![]);
                brain.register_activity(Activity::Idle, vec![], vec![]);
                brain.register_activity(Activity::Panic, vec![], vec![]);
                brain.register_activity(Activity::PreRaid, vec![], vec![]);
                brain.register_activity(Activity::Raid, vec![], vec![]);
                brain.register_activity(Activity::Hide, vec![], vec![]);
                brain.schedule = Some(if is_baby {
                    BrainSchedule::BabyVillagerActivity
                } else {
                    BrainSchedule::VillagerActivity
                });
                brain.use_default_activity();
                Some(brain)
            }
            _ if kind.entity_type_name() == "minecraft:frog" => {
                let mut brain = Self::default();
                for sensor in [
                    SensorType::NearestLivingEntities,
                    SensorType::HurtBy,
                    SensorType::FrogAttackables,
                    SensorType::FrogTemptations,
                    SensorType::IsInWater,
                ] {
                    brain.add_sensor(sensor, random.as_deref_mut());
                }
                for mem in [
                    MemoryModuleType::WalkTarget,
                    MemoryModuleType::LookTarget,
                    MemoryModuleType::AttackTarget,
                    MemoryModuleType::BreedTarget,
                    MemoryModuleType::Path,
                    MemoryModuleType::CantReachWalkTargetSince,
                    MemoryModuleType::TemptationCooldownTicks,
                    MemoryModuleType::LongJumpCooldownTicks,
                    MemoryModuleType::LongJumpMidJump,
                    MemoryModuleType::IsPregnant,
                    MemoryModuleType::IsPanicking,
                ] {
                    brain.register_memory(mem);
                }
                // Paper FrogAi activities with exact entry conditions & exit-erased memories.
                brain.register_activity(Activity::Core, vec![], vec![]);
                brain.register_activity(
                    Activity::Idle,
                    vec![
                        (MemoryModuleType::LongJumpMidJump, MemoryStatus::ValueAbsent),
                        (MemoryModuleType::IsInWater, MemoryStatus::ValueAbsent),
                    ],
                    vec![],
                );
                brain.register_activity(
                    Activity::Swim,
                    vec![
                        (MemoryModuleType::LongJumpMidJump, MemoryStatus::ValueAbsent),
                        (MemoryModuleType::IsInWater, MemoryStatus::ValuePresent),
                    ],
                    vec![],
                );
                brain.register_activity(
                    Activity::LaySpawn,
                    vec![
                        (MemoryModuleType::LongJumpMidJump, MemoryStatus::ValueAbsent),
                        (MemoryModuleType::IsPregnant, MemoryStatus::ValuePresent),
                    ],
                    vec![],
                );
                brain.register_activity(
                    Activity::LongJump,
                    vec![
                        (MemoryModuleType::TemptingPlayer, MemoryStatus::ValueAbsent),
                        (MemoryModuleType::BreedTarget, MemoryStatus::ValueAbsent),
                        (
                            MemoryModuleType::LongJumpCooldownTicks,
                            MemoryStatus::ValueAbsent,
                        ),
                        (MemoryModuleType::IsInWater, MemoryStatus::ValueAbsent),
                    ],
                    vec![],
                );
                brain.register_activity(
                    Activity::Tongue,
                    vec![(MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent)],
                    vec![MemoryModuleType::AttackTarget],
                );
                brain.use_default_activity();
                Some(brain)
            }
            _ => None,
        }
    }
}

/// Whether `kind` currently mounts the unified [`MobBrain`] component.
#[inline]
pub fn mob_uses_brain(kind: MobKind) -> bool {
    kind == MobKind::Villager || kind.entity_type_name() == "minecraft:frog"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_three_states_ttl_boundary_and_empty_collection_clear_match_paper() {
        let mut brain = MobBrain::default();
        // Unregistered memory returns false for ALL three MemoryStatus values.
        assert!(!brain.check_memory(MemoryModuleType::AttackTarget, MemoryStatus::Registered));
        assert!(!brain.check_memory(MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent));
        assert!(!brain.check_memory(MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent));
        // Writing to an unregistered slot is a no-op (Paper Brain.setMemoryInternal).
        brain.set_memory(MemoryModuleType::AttackTarget, MemoryValue::Entity(7));
        assert!(!brain.has_memory_value(MemoryModuleType::AttackTarget));

        // Registered but empty -> Registered & ValueAbsent true, ValuePresent false.
        brain.register_memory(MemoryModuleType::AttackTarget);
        assert!(brain.check_memory(MemoryModuleType::AttackTarget, MemoryStatus::Registered));
        assert!(brain.check_memory(MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent));
        assert!(!brain.check_memory(MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent));

        // TTL boundary (`MemorySlot.tick`): ttl=1 survives 1 tick (1->0), clears on 2nd tick (0<=0).
        brain.set_memory_with_expiry(MemoryModuleType::AttackTarget, MemoryValue::Entity(7), 1);
        assert!(brain.has_memory_value(MemoryModuleType::AttackTarget));
        brain.forget_outdated_memories();
        assert!(brain.has_memory_value(MemoryModuleType::AttackTarget));
        assert_eq!(
            brain.time_until_expiry(MemoryModuleType::AttackTarget),
            Some(0)
        );
        brain.forget_outdated_memories();
        assert!(!brain.has_memory_value(MemoryModuleType::AttackTarget));

        // ttl=0 clears on the very first forgetOutdatedMemories() tick.
        brain.set_memory_with_expiry(MemoryModuleType::AttackTarget, MemoryValue::Entity(9), 0);
        brain.forget_outdated_memories();
        assert!(!brain.has_memory_value(MemoryModuleType::AttackTarget));

        // Empty collections clear the memory slot instead of storing empty vectors.
        brain.register_memory(MemoryModuleType::UnreachableTongueTargets);
        brain.set_memory(
            MemoryModuleType::UnreachableTongueTargets,
            MemoryValue::UuidList(vec![Uuid::new_v4()]),
        );
        assert!(brain.has_memory_value(MemoryModuleType::UnreachableTongueTargets));
        brain.set_memory(
            MemoryModuleType::UnreachableTongueTargets,
            MemoryValue::UuidList(vec![]),
        );
        assert!(!brain.has_memory_value(MemoryModuleType::UnreachableTongueTargets));
    }

    #[test]
    fn sensor_initial_phase_and_scan_period_match_paper() {
        let mut rng = LegacyRandomSource::new(42);
        let mut s = SensorInstance::new(SensorType::NearestLivingEntities);
        assert_eq!(s.scan_rate, 20);
        s.randomly_delay_start(&mut rng);
        let initial = s.time_to_tick;
        assert!((0..20).contains(&initial));

        // First fire happens after `max(1, initial)` ticks (`--timeToTick <= 0`).
        let expected_first = initial.max(1);
        let mut fires = Vec::new();
        for tick in 1..=65 {
            if s.tick_due() {
                fires.push(tick);
            }
        }
        assert_eq!(fires[0], expected_first);
        assert_eq!(fires[1] - fires[0], 20);
        assert_eq!(fires[2] - fires[1], 20);

        assert_eq!(SensorType::ArmadilloScareDetected.scan_rate(), 5);
        assert_eq!(SensorType::SecondaryPois.scan_rate(), 40);
        assert_eq!(SensorType::GolemDetected.scan_rate(), 200);
    }

    #[test]
    fn brain_nbt_persists_only_serializable_memories_and_preserves_ttl() {
        let mut brain = MobBrain::for_species(MobKind::Villager, false, None).unwrap();
        let home = GlobalPos::new("minecraft:overworld", BlockPos::new(10, 64, -5));
        let job = GlobalPos::new("minecraft:overworld", BlockPos::new(14, 64, -2));
        brain.set_memory(MemoryModuleType::Home, MemoryValue::GlobalPos(home.clone()));
        brain.set_memory(
            MemoryModuleType::JobSite,
            MemoryValue::GlobalPos(job.clone()),
        );
        brain.set_memory(MemoryModuleType::LastWorkedAtPoi, MemoryValue::Long(12_345));
        brain.set_memory_with_expiry(
            MemoryModuleType::GolemDetectedRecently,
            MemoryValue::Bool(true),
            599,
        );
        // Transient non-serializable memories must NEVER appear in NBT.
        brain.set_memory(MemoryModuleType::NearestHostile, MemoryValue::Entity(99));
        brain.set_memory(
            MemoryModuleType::WalkTarget,
            MemoryValue::WalkTarget(BrainWalkTarget {
                target: BrainPositionTarget::Block(BlockPos::new(1, 2, 3)),
                speed_modifier: 0.5,
                close_enough_dist: 1,
            }),
        );

        let nbt = brain.to_nbt();
        let mems = nbt.get_compound("memories").unwrap();
        assert!(mems.get("minecraft:home").is_some());
        assert!(mems.get("minecraft:job_site").is_some());
        assert!(mems.get("minecraft:last_worked_at_poi").is_some());
        assert!(mems.get("minecraft:golem_detected_recently").is_some());
        assert!(mems.get("minecraft:nearest_hostile").is_none());
        assert!(mems.get("minecraft:walk_target").is_none());

        let mut restored = MobBrain::for_species(MobKind::Villager, false, None).unwrap();
        restored.load_nbt(&nbt);
        assert_eq!(
            restored.get_memory(MemoryModuleType::Home),
            Some(&MemoryValue::GlobalPos(home))
        );
        assert_eq!(
            restored.get_memory(MemoryModuleType::JobSite),
            Some(&MemoryValue::GlobalPos(job))
        );
        assert_eq!(
            restored.get_memory(MemoryModuleType::LastWorkedAtPoi),
            Some(&MemoryValue::Long(12_345))
        );
        assert_eq!(
            restored.get_memory(MemoryModuleType::GolemDetectedRecently),
            Some(&MemoryValue::Bool(true))
        );
        assert_eq!(
            restored.time_until_expiry(MemoryModuleType::GolemDetectedRecently),
            Some(599)
        );
        assert!(!restored.has_memory_value(MemoryModuleType::NearestHostile));
        assert!(!restored.has_memory_value(MemoryModuleType::WalkTarget));
    }

    #[test]
    fn villager_schedules_and_entity_reference_invalidation_match_paper_26_3() {
        // Adult schedule (`Timelines.VILLAGER_SCHEDULE`): 10 Idle, 2000 Work, 9000 Meet, 11000 Idle, 12000 Rest.
        assert_eq!(
            BrainSchedule::VillagerActivity.activity_at(0),
            Activity::Rest
        );
        assert_eq!(
            BrainSchedule::VillagerActivity.activity_at(9),
            Activity::Rest
        );
        assert_eq!(
            BrainSchedule::VillagerActivity.activity_at(10),
            Activity::Idle
        );
        assert_eq!(
            BrainSchedule::VillagerActivity.activity_at(1_999),
            Activity::Idle
        );
        assert_eq!(
            BrainSchedule::VillagerActivity.activity_at(2_000),
            Activity::Work
        );
        assert_eq!(
            BrainSchedule::VillagerActivity.activity_at(8_999),
            Activity::Work
        );
        assert_eq!(
            BrainSchedule::VillagerActivity.activity_at(9_000),
            Activity::Meet
        );
        assert_eq!(
            BrainSchedule::VillagerActivity.activity_at(11_000),
            Activity::Idle
        );
        assert_eq!(
            BrainSchedule::VillagerActivity.activity_at(12_000),
            Activity::Rest
        );

        // Baby schedule: 10 Idle, 3000 Play, 6000 Idle, 10000 Play, 12000 Rest.
        assert_eq!(
            BrainSchedule::BabyVillagerActivity.activity_at(2_999),
            Activity::Idle
        );
        assert_eq!(
            BrainSchedule::BabyVillagerActivity.activity_at(3_000),
            Activity::Play
        );
        assert_eq!(
            BrainSchedule::BabyVillagerActivity.activity_at(6_000),
            Activity::Idle
        );
        assert_eq!(
            BrainSchedule::BabyVillagerActivity.activity_at(10_000),
            Activity::Play
        );
        assert_eq!(
            BrainSchedule::BabyVillagerActivity.activity_at(12_000),
            Activity::Rest
        );

        // Entity reference invalidation clears dead/removed single & list references.
        let mut brain = MobBrain::for_species(MobKind::Villager, false, None).unwrap();
        brain.set_memory(MemoryModuleType::NearestHostile, MemoryValue::Entity(50));
        brain.set_memory(
            MemoryModuleType::NearestLivingEntities,
            MemoryValue::EntityList(vec![10, 50, 20]),
        );
        brain.purge_invalid_entities(|id| id != 50);
        assert!(!brain.has_memory_value(MemoryModuleType::NearestHostile));
        assert_eq!(
            brain.get_memory(MemoryModuleType::NearestLivingEntities),
            Some(&MemoryValue::EntityList(vec![10, 20]))
        );
        brain.purge_invalid_entities(|_| false);
        assert!(!brain.has_memory_value(MemoryModuleType::NearestLivingEntities));
    }
}
