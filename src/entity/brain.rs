//! Paper 26.3 `Brain`, typed `MemoryModuleType` / `MemorySlot`, `SensorType`, `Activity`,
//! and `Timeline`-backed `BrainSchedule` foundations.
//!
//! Kept in a dedicated ECS component ([`MobBrain`]) mounted only on Brain-driven species so
//! non-Brain mobs incur zero overhead and `MobCore` stays compact (`<= 40` bytes).

use std::collections::{BTreeMap, HashMap, HashSet};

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

    /// Runtime shapes include transient slots without an NBT codec. HurtBy currently
    /// records damage presence. Dummy and the unimplemented spear status have no value.
    fn accepts(self, value: &MemoryValue) -> bool {
        match self {
            Self::Dummy | Self::SpearStatus => false,
            Self::Home
            | Self::JobSite
            | Self::PotentialJobSite
            | Self::MeetingPoint
            | Self::HidingPlace
            | Self::LikedNoteblockPosition => matches!(value, MemoryValue::GlobalPos(_)),
            Self::SecondaryJobSite
            | Self::DoorsToClose
            | Self::VisitedBlockPositions
            | Self::UnreachableTransportBlockPositions
            | Self::SnifferExploredPositions => matches!(value, MemoryValue::GlobalPosList(_)),
            Self::NearestLivingEntities
            | Self::NearestVisibleLivingEntities
            | Self::VisibleVillagerBabies
            | Self::NearestPlayers
            | Self::NearestVisibleAttackablePlayers
            | Self::NearbyAdultPiglins
            | Self::NearestVisibleAdultPiglins
            | Self::NearestVisibleAdultHoglins => matches!(value, MemoryValue::EntityList(_)),
            Self::NearestVisiblePlayer
            | Self::NearestVisibleAttackablePlayer
            | Self::AttackTarget
            | Self::InteractionTarget
            | Self::BreedTarget
            | Self::RideTarget
            | Self::HurtByEntity
            | Self::AvoidTarget
            | Self::NearestHostile
            | Self::NearestAttackable
            | Self::NearestVisibleAdult
            | Self::NearestVisibleWantedItem
            | Self::NearestVisibleNemesis
            | Self::TemptingPlayer
            | Self::NearestVisibleHuntableHoglin
            | Self::NearestVisibleBabyHoglin
            | Self::NearestTargetablePlayerNotWearingGold
            | Self::NearestVisibleAdultPiglin
            | Self::NearestVisibleZombified
            | Self::NearestPlayerHoldingWantedItem
            | Self::RoarTarget => matches!(value, MemoryValue::Entity(_)),
            Self::WalkTarget => matches!(value, MemoryValue::WalkTarget(_)),
            Self::LookTarget => matches!(value, MemoryValue::LookTarget(_)),
            Self::AttackCoolingDown
            | Self::HurtBy
            | Self::GolemDetectedRecently
            | Self::DangerDetectedRecently
            | Self::LongJumpMidJump
            | Self::HasHuntingCooldown
            | Self::IsPanicking
            | Self::UniversalAnger
            | Self::AdmiringItem
            | Self::DisableWalkToAdmireItem
            | Self::AdmiringDisabled
            | Self::HuntedRecently
            | Self::Dancing
            | Self::AteRecently
            | Self::Pacified
            | Self::SnifferDigging
            | Self::SnifferHappy => matches!(value, MemoryValue::Bool(_)),
            Self::Path => matches!(value, MemoryValue::PathPresent),
            Self::NearestBed
            | Self::CelebrateLocation
            | Self::NearestRepellent
            | Self::DisturbanceLocation
            | Self::SnifferSniffingTarget
            | Self::BreezeJumpTarget => matches!(value, MemoryValue::BlockPos(_)),
            Self::HeardBellTime
            | Self::CantReachWalkTargetSince
            | Self::LastSlept
            | Self::LastWoken
            | Self::LastWorkedAtPoi => matches!(value, MemoryValue::Long(_)),
            Self::PlayDeadTicks
            | Self::TemptationCooldownTicks
            | Self::GazeCooldownTicks
            | Self::LongJumpCooldownTicks
            | Self::RamCooldownTicks
            | Self::TransportItemsCooldownTicks
            | Self::ChargeCooldownTicks
            | Self::AttackTargetCooldown
            | Self::SpearFleeingTime
            | Self::SpearEngageTime
            | Self::TimeTryingToReachAdmireItem
            | Self::VisibleAdultPiglinCount
            | Self::VisibleAdultHoglinCount
            | Self::LikedNoteblockCooldownTicks
            | Self::ItemPickupCooldownTicks => matches!(value, MemoryValue::Int(_)),
            Self::RamTarget | Self::SpearFleeingPosition | Self::SpearChargePosition => {
                matches!(value, MemoryValue::Vec3(_))
            }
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
            | Self::BreezeLeavingWater => matches!(value, MemoryValue::Unit),
            Self::UnreachableTongueTargets => matches!(value, MemoryValue::UuidList(_)),
            Self::AngryAt | Self::LikedPlayer => matches!(value, MemoryValue::Uuid(_)),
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
            Self::HoglinSpecificSensor => &[
                NearestVisibleLivingEntities,
                NearestRepellent,
                NearestVisibleAdultPiglin,
                NearestVisibleAdultHoglins,
                VisibleAdultPiglinCount,
                VisibleAdultHoglinCount,
            ],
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

/// Paper `net.minecraft.world.entity.ai.behavior.Behavior.Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BehaviorStatus {
    Stopped,
    Running,
}

/// Paper `GateBehavior.OrderPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderPolicy {
    Ordered,
    Shuffled,
}

/// Paper `GateBehavior.RunningPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunningPolicy {
    RunOne,
    TryAll,
}

/// Paper `ShootTongue.State`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TonguePhase {
    MoveToTarget,
    CatchAnimation,
    EatAnimation,
    Done,
}

/// Per-attempt state for LongJumpToRandomPos. Dropped on interruption.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GoatJump {
    pub origin: Vec3,
    pub candidates: Vec<(BlockPos, u32)>,
    pub tries: u8,
    pub pending: Option<(BlockPos, Vec3)>,
    pub launch: Option<(i64, Vec3)>,
}

/// Concrete reusable & species-specific Brain behaviors (`BehaviorControl`).
#[derive(Debug, Clone, PartialEq)]
pub enum BehaviorKind {
    // Core / shared behaviors
    Swim {
        chance: f32,
    },
    AnimalPanic {
        speed_multiplier: f32,
    },
    LookAtTargetSink,
    MoveToTargetSink {
        remaining_cooldown: i32,
        last_target: Option<BlockPos>,
        speed_modifier: f32,
    },
    CountDownCooldownTicks {
        memory: MemoryModuleType,
    },
    StartAttacking {
        only_when_not_breeding: bool,
    },
    StopAttackingIfTargetInvalid,
    FollowTemptation {
        speed_multiplier: f32,
    },
    SetEntityLookTargetSometimes {
        max_dist: f32,
        min_interval: i32,
        max_interval: i32,
        ticks_until_next: i32,
    },
    SetWalkTargetFromLookTarget {
        speed_multiplier: f32,
        close_enough: i32,
    },
    RandomStroll {
        speed_multiplier: f32,
        swim: bool,
    },
    TriggerIfOnGround,
    TriggerIfInWater,
    DoNothing,
    UpdateActivityFromSchedule,
    InteractWithDoor,
    AnimalMakeLove {
        due: i64,
    },
    // Frog behaviors
    ShootTongue {
        phase: TonguePhase,
        eat_timer: i32,
        calc_path_counter: i32,
    },
    Croak {
        croak_counter: i32,
    },
    TryFindLand {
        range: i32,
        speed_multiplier: f32,
        next_start_tick: i64,
    },
    TryFindLandNearLiquid {
        range: i32,
        speed_multiplier: f32,
        next_start_tick: i64,
    },
    TryLaySpawnOnFluidNearLand,
    GoatLongJump(Box<GoatJump>),
    LongJumpToPreferredBlock {
        min_cooldown: i32,
        max_cooldown: i32,
        max_height: i32,
        max_width: i32,
        speed_multiplier: f32,
    },
    LongJumpMidJump {
        min_cooldown: i32,
        max_cooldown: i32,
    },
    // Villager behaviors
    VillagerPanicTrigger,
    WorkAtPoi,
    SleepInBed,
    WakeUp,
    SetWalkTargetFromBlockMemory {
        memory: MemoryModuleType,
        speed_multiplier: f32,
        close_enough: i32,
        too_far: i32,
    },
    StrollAroundPoi {
        memory: MemoryModuleType,
        speed_multiplier: f32,
        max_dist: i32,
    },
    ValidateNearbyPoi {
        memory: MemoryModuleType,
    },
    /// Probe/test behavior identified by numeric ID for deterministic trace replay.
    Custom(u16),
}

/// Weighted child inside a [`BehaviorNode::Gate`] (`ShufflingList.WeightedEntry`).
#[derive(Debug, Clone, PartialEq)]
pub struct WeightedBehavior {
    pub weight: i32,
    pub node: BehaviorNode,
}

/// Recursive Paper `BehaviorControl` tree (`Behavior`, `OneShot`, `GateBehavior` / `RunOne`).
#[derive(Debug, Clone, PartialEq)]
pub enum BehaviorNode {
    Timed {
        entry_condition: Vec<(MemoryModuleType, MemoryStatus)>,
        min_duration: i32,
        max_duration: i32,
        status: BehaviorStatus,
        end_timestamp: i64,
        kind: BehaviorKind,
    },
    OneShot {
        entry_condition: Vec<(MemoryModuleType, MemoryStatus)>,
        status: BehaviorStatus,
        kind: BehaviorKind,
    },
    Gate {
        entry_condition: Vec<(MemoryModuleType, MemoryStatus)>,
        exit_erased_memories: Vec<MemoryModuleType>,
        order_policy: OrderPolicy,
        running_policy: RunningPolicy,
        status: BehaviorStatus,
        children: Vec<WeightedBehavior>,
    },
}

impl BehaviorNode {
    pub fn timed(
        entry_condition: Vec<(MemoryModuleType, MemoryStatus)>,
        min_duration: i32,
        max_duration: i32,
        kind: BehaviorKind,
    ) -> Self {
        Self::Timed {
            entry_condition,
            min_duration,
            max_duration: max_duration.max(min_duration),
            status: BehaviorStatus::Stopped,
            end_timestamp: 0,
            kind,
        }
    }

    pub fn one_shot(
        entry_condition: Vec<(MemoryModuleType, MemoryStatus)>,
        kind: BehaviorKind,
    ) -> Self {
        Self::OneShot {
            entry_condition,
            status: BehaviorStatus::Stopped,
            kind,
        }
    }

    pub fn gate(
        entry_condition: Vec<(MemoryModuleType, MemoryStatus)>,
        exit_erased_memories: Vec<MemoryModuleType>,
        order_policy: OrderPolicy,
        running_policy: RunningPolicy,
        children: Vec<(BehaviorNode, i32)>,
    ) -> Self {
        Self::Gate {
            entry_condition,
            exit_erased_memories,
            order_policy,
            running_policy,
            status: BehaviorStatus::Stopped,
            children: children
                .into_iter()
                .map(|(node, weight)| WeightedBehavior {
                    weight: weight.max(1),
                    node,
                })
                .collect(),
        }
    }

    /// Paper `RunOne`: shuffled `GateBehavior` with `RunningPolicy::RunOne`.
    pub fn run_one(
        entry_condition: Vec<(MemoryModuleType, MemoryStatus)>,
        children: Vec<(BehaviorNode, i32)>,
    ) -> Self {
        Self::gate(
            entry_condition,
            Vec::new(),
            OrderPolicy::Shuffled,
            RunningPolicy::RunOne,
            children,
        )
    }

    pub fn status(&self) -> BehaviorStatus {
        match self {
            Self::Timed { status, .. }
            | Self::OneShot { status, .. }
            | Self::Gate { status, .. } => *status,
        }
    }

    /// Collects all memory types required by this behavior and any nested gate children
    /// (`BehaviorControl.getRequiredMemories()`).
    pub fn collect_required_memories(&self, out: &mut Vec<MemoryModuleType>) {
        match self {
            Self::Timed {
                entry_condition, ..
            }
            | Self::OneShot {
                entry_condition, ..
            } => {
                for &(m, _) in entry_condition {
                    out.push(m);
                }
            }
            Self::Gate {
                entry_condition,
                exit_erased_memories,
                children,
                ..
            } => {
                for &(m, _) in entry_condition {
                    out.push(m);
                }
                for &m in exit_erased_memories {
                    out.push(m);
                }
                for child in children {
                    child.node.collect_required_memories(out);
                }
            }
        }
    }

    fn has_required_memories(
        brain: &MobBrain,
        entry_condition: &[(MemoryModuleType, MemoryStatus)],
    ) -> bool {
        entry_condition
            .iter()
            .all(|&(mem, status)| brain.check_memory(mem, status))
    }

    /// Paper `BehaviorControl.tryStart(level, body, timestamp)`.
    pub fn try_start(
        &mut self,
        brain: &mut MobBrain,
        game_time: i64,
        rng: &mut LegacyRandomSource,
        exec: &mut impl BrainExecutor,
    ) -> bool {
        match self {
            Self::Timed {
                entry_condition,
                min_duration,
                max_duration,
                status,
                end_timestamp,
                kind,
            } => {
                if !Self::has_required_memories(brain, entry_condition) {
                    return false;
                }
                if !exec.check_extra_start_conditions(brain, kind, game_time) {
                    return false;
                }
                *status = BehaviorStatus::Running;
                let span = (*max_duration - *min_duration + 1).max(1) as u32;
                let duration = i64::from(*min_duration) + i64::from(rng.next_u32_bounded(span));
                *end_timestamp = game_time + duration;
                exec.start_behavior(brain, kind, game_time, rng);
                true
            }
            Self::OneShot {
                entry_condition,
                status,
                kind,
            } => {
                if !Self::has_required_memories(brain, entry_condition) {
                    return false;
                }
                if exec.trigger_one_shot(brain, kind, game_time, rng) {
                    *status = BehaviorStatus::Running;
                    true
                } else {
                    false
                }
            }
            Self::Gate {
                entry_condition,
                order_policy,
                running_policy,
                status,
                children,
                ..
            } => {
                if !Self::has_required_memories(brain, entry_condition) {
                    return false;
                }
                *status = BehaviorStatus::Running;
                if *order_policy == OrderPolicy::Shuffled {
                    shuffle_weighted_behaviors(children, rng);
                }
                match running_policy {
                    RunningPolicy::RunOne => {
                        for child in children.iter_mut() {
                            if child.node.status() == BehaviorStatus::Stopped
                                && child.node.try_start(brain, game_time, rng, exec)
                            {
                                break;
                            }
                        }
                    }
                    RunningPolicy::TryAll => {
                        for child in children.iter_mut() {
                            if child.node.status() == BehaviorStatus::Stopped {
                                child.node.try_start(brain, game_time, rng, exec);
                            }
                        }
                    }
                }
                true
            }
        }
    }

    /// Paper `BehaviorControl.tickOrStop(level, body, timestamp)`.
    pub fn tick_or_stop(
        &mut self,
        brain: &mut MobBrain,
        game_time: i64,
        rng: &mut LegacyRandomSource,
        exec: &mut impl BrainExecutor,
    ) {
        match self {
            Self::Timed {
                end_timestamp,
                kind,
                ..
            } => {
                let timed_out = game_time > *end_timestamp;
                if !timed_out && exec.can_still_use(brain, kind, game_time) {
                    exec.tick_behavior(brain, kind, game_time, rng);
                } else {
                    self.do_stop(brain, game_time, rng, exec);
                }
            }
            Self::OneShot { .. } => {
                self.do_stop(brain, game_time, rng, exec);
            }
            Self::Gate { children, .. } => {
                for child in children.iter_mut() {
                    if child.node.status() == BehaviorStatus::Running {
                        child.node.tick_or_stop(brain, game_time, rng, exec);
                    }
                }
                if children
                    .iter()
                    .all(|child| child.node.status() != BehaviorStatus::Running)
                {
                    self.do_stop(brain, game_time, rng, exec);
                }
            }
        }
    }

    /// Paper `BehaviorControl.doStop(level, body, timestamp)`.
    pub fn do_stop(
        &mut self,
        brain: &mut MobBrain,
        game_time: i64,
        rng: &mut LegacyRandomSource,
        exec: &mut impl BrainExecutor,
    ) {
        match self {
            Self::Timed { status, kind, .. } => {
                *status = BehaviorStatus::Stopped;
                exec.stop_behavior(brain, kind, game_time, rng);
            }
            Self::OneShot { status, .. } => {
                *status = BehaviorStatus::Stopped;
            }
            Self::Gate {
                status,
                children,
                exit_erased_memories,
                ..
            } => {
                *status = BehaviorStatus::Stopped;
                for child in children.iter_mut() {
                    if child.node.status() == BehaviorStatus::Running {
                        child.node.do_stop(brain, game_time, rng, exec);
                    }
                }
                for &mem in exit_erased_memories.iter() {
                    brain.erase_memory(mem);
                }
            }
        }
    }
}

/// Paper `ShufflingList.shuffle`: assigns `-random.powf(1.0 / weight)` and sorts ascending.
pub fn shuffle_weighted_behaviors(entries: &mut [WeightedBehavior], rng: &mut LegacyRandomSource) {
    let mut keys: Vec<(f64, usize)> = entries
        .iter()
        .enumerate()
        .map(|(idx, e)| {
            let r = rng.next_f32();
            let k = -f64::from(r).powf(1.0 / f64::from(e.weight.max(1)));
            (k, idx)
        })
        .collect();
    keys.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut perm: Vec<usize> = keys.into_iter().map(|(_, idx)| idx).collect();
    for i in 0..perm.len() {
        while perm[i] != i {
            let target = perm[i];
            entries.swap(i, target);
            perm.swap(i, target);
        }
    }
}

/// Host callbacks invoked during [`MobBrain::tick_with`] and [`MobBrain::stop_all`].
pub trait BrainExecutor {
    fn run_sensor(&mut self, brain: &mut MobBrain, sensor: SensorType, game_time: i64);

    fn check_extra_start_conditions(
        &mut self,
        _brain: &mut MobBrain,
        _kind: &mut BehaviorKind,
        _game_time: i64,
    ) -> bool {
        true
    }

    fn start_behavior(
        &mut self,
        _brain: &mut MobBrain,
        _kind: &mut BehaviorKind,
        _game_time: i64,
        _rng: &mut LegacyRandomSource,
    ) {
    }

    fn can_still_use(
        &mut self,
        _brain: &mut MobBrain,
        _kind: &mut BehaviorKind,
        _game_time: i64,
    ) -> bool {
        false
    }

    fn tick_behavior(
        &mut self,
        _brain: &mut MobBrain,
        _kind: &mut BehaviorKind,
        _game_time: i64,
        _rng: &mut LegacyRandomSource,
    ) {
    }

    fn stop_behavior(
        &mut self,
        _brain: &mut MobBrain,
        _kind: &mut BehaviorKind,
        _game_time: i64,
        _rng: &mut LegacyRandomSource,
    ) {
    }

    fn trigger_one_shot(
        &mut self,
        _brain: &mut MobBrain,
        _kind: &mut BehaviorKind,
        _game_time: i64,
        _rng: &mut LegacyRandomSource,
    ) -> bool {
        false
    }
}

/// ECS component holding a Brain-driven mob's registered typed memories, sensors, activities,
/// prioritized behavior tree, and schedule state (`net.minecraft.world.entity.ai.Brain`).
#[derive(Debug, Clone)]
pub struct MobBrain {
    memories: HashMap<MemoryModuleType, MemorySlot>,
    pub sensors: Vec<SensorInstance>,
    pub behaviors: BTreeMap<i32, Vec<(Activity, Vec<BehaviorNode>)>>,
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
            behaviors: BTreeMap::new(),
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

    /// Paper `Brain.addActivity`: registers activity conditions, exit-erased memories, and
    /// `(priority, BehaviorNode)` pairs while auto-registering all required memories.
    pub fn add_activity_behaviors(
        &mut self,
        activity: Activity,
        behaviors: Vec<(i32, BehaviorNode)>,
        conditions: Vec<(MemoryModuleType, MemoryStatus)>,
        erase_on_stop: Vec<MemoryModuleType>,
    ) {
        self.register_activity(activity, conditions, erase_on_stop);
        let mut required = Vec::new();
        for (priority, node) in behaviors {
            required.clear();
            node.collect_required_memories(&mut required);
            for &mem in &required {
                self.register_memory(mem);
            }
            let by_act = self.behaviors.entry(priority).or_default();
            if let Some((_, list)) = by_act.iter_mut().find(|(a, _)| *a == activity) {
                list.push(node);
            } else {
                by_act.push((activity, vec![node]));
            }
        }
    }

    /// Paper `Brain.tick`:
    /// 1. `forgetOutdatedMemories`
    /// 2. `tickSensors`
    /// 3. `startEachNonRunningBehavior`
    /// 4. `tickEachRunningBehavior`
    pub fn tick_with(
        &mut self,
        game_time: i64,
        rng: &mut LegacyRandomSource,
        exec: &mut impl BrainExecutor,
    ) {
        self.forget_outdated_memories();

        let mut due_sensors = Vec::new();
        for sensor in &mut self.sensors {
            if sensor.tick_due() {
                due_sensors.push(sensor.kind);
            }
        }
        for sensor_kind in due_sensors {
            exec.run_sensor(self, sensor_kind, game_time);
        }

        let mut behaviors = std::mem::take(&mut self.behaviors);
        // 3. startEachNonRunningBehavior (priority ascending, active activities only).
        for by_activity in behaviors.values_mut() {
            for (activity, nodes) in by_activity.iter_mut() {
                if self.is_active(*activity) {
                    for node in nodes.iter_mut() {
                        if node.status() == BehaviorStatus::Stopped {
                            node.try_start(self, game_time, rng, exec);
                        }
                    }
                }
            }
        }
        // 4. tickEachRunningBehavior (all currently running behaviors in priority order).
        for by_activity in behaviors.values_mut() {
            for (_, nodes) in by_activity.iter_mut() {
                for node in nodes.iter_mut() {
                    if node.status() == BehaviorStatus::Running {
                        node.tick_or_stop(self, game_time, rng, exec);
                    }
                }
            }
        }
        self.behaviors = behaviors;
    }

    /// Paper `Brain.stopAll(level, body)`.
    pub fn stop_all(
        &mut self,
        game_time: i64,
        rng: &mut LegacyRandomSource,
        exec: &mut impl BrainExecutor,
    ) {
        let mut behaviors = std::mem::take(&mut self.behaviors);
        for by_activity in behaviors.values_mut() {
            for (_, nodes) in by_activity.iter_mut() {
                for node in nodes.iter_mut() {
                    if node.status() == BehaviorStatus::Running {
                        node.do_stop(self, game_time, rng, exec);
                    }
                }
            }
        }
        self.behaviors = behaviors;
    }

    /// Number of top-level behaviors currently in [`BehaviorStatus::Running`].
    pub fn running_behavior_count(&self) -> usize {
        self.behaviors
            .values()
            .flat_map(|by_act| by_act.iter())
            .flat_map(|(_, nodes)| nodes.iter())
            .filter(|n| n.status() == BehaviorStatus::Running)
            .count()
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
        self.try_write(ty, value, MemorySlot::NEVER_EXPIRE);
    }

    pub fn set_memory_with_expiry(&mut self, ty: MemoryModuleType, value: MemoryValue, ttl: i64) {
        self.try_write(ty, value, ttl);
    }

    pub(crate) fn try_write(&mut self, ty: MemoryModuleType, value: MemoryValue, ttl: i64) -> bool {
        let Some(slot) = self.memories.get_mut(&ty) else {
            return false;
        };
        if !ty.accepts(&value) {
            return false;
        }
        if value.is_empty_collection() {
            slot.clear();
        } else {
            slot.set_with_ttl(value, ttl);
        }
        true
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
    /// including the shared frog and tadpole core.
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
                brain.add_activity_behaviors(
                    Activity::Core,
                    vec![
                        (
                            0,
                            BehaviorNode::timed(vec![], 60, 60, BehaviorKind::Swim { chance: 0.8 }),
                        ),
                        (
                            0,
                            BehaviorNode::one_shot(vec![], BehaviorKind::InteractWithDoor),
                        ),
                        (
                            0,
                            BehaviorNode::timed(
                                vec![(MemoryModuleType::LookTarget, MemoryStatus::ValuePresent)],
                                45,
                                90,
                                BehaviorKind::LookAtTargetSink,
                            ),
                        ),
                        (
                            0,
                            BehaviorNode::timed(vec![], 60, 60, BehaviorKind::VillagerPanicTrigger),
                        ),
                        (0, BehaviorNode::one_shot(vec![], BehaviorKind::WakeUp)),
                        (
                            0,
                            BehaviorNode::one_shot(
                                vec![(MemoryModuleType::JobSite, MemoryStatus::ValuePresent)],
                                BehaviorKind::ValidateNearbyPoi {
                                    memory: MemoryModuleType::JobSite,
                                },
                            ),
                        ),
                        (
                            1,
                            BehaviorNode::timed(
                                vec![
                                    (
                                        MemoryModuleType::CantReachWalkTargetSince,
                                        MemoryStatus::Registered,
                                    ),
                                    (MemoryModuleType::Path, MemoryStatus::ValueAbsent),
                                    (MemoryModuleType::WalkTarget, MemoryStatus::ValuePresent),
                                ],
                                150,
                                250,
                                BehaviorKind::MoveToTargetSink {
                                    remaining_cooldown: 0,
                                    last_target: None,
                                    speed_modifier: 0.5,
                                },
                            ),
                        ),
                    ],
                    vec![],
                    vec![],
                );
                if is_baby {
                    brain.add_activity_behaviors(
                        Activity::Play,
                        vec![
                            (
                                5,
                                BehaviorNode::run_one(
                                    vec![(MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent)],
                                    vec![
                                        (
                                            BehaviorNode::one_shot(
                                                vec![(
                                                    MemoryModuleType::WalkTarget,
                                                    MemoryStatus::ValueAbsent,
                                                )],
                                                BehaviorKind::RandomStroll {
                                                    speed_multiplier: 0.5,
                                                    swim: false,
                                                },
                                            ),
                                            1,
                                        ),
                                        (
                                            BehaviorNode::timed(
                                                vec![],
                                                20,
                                                40,
                                                BehaviorKind::DoNothing,
                                            ),
                                            2,
                                        ),
                                    ],
                                ),
                            ),
                            (
                                99,
                                BehaviorNode::one_shot(
                                    vec![],
                                    BehaviorKind::UpdateActivityFromSchedule,
                                ),
                            ),
                        ],
                        vec![],
                        vec![],
                    );
                } else {
                    brain.add_activity_behaviors(
                        Activity::Work,
                        vec![
                            (
                                2,
                                BehaviorNode::one_shot(
                                    vec![
                                        (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
                                        (MemoryModuleType::JobSite, MemoryStatus::ValuePresent),
                                    ],
                                    BehaviorKind::SetWalkTargetFromBlockMemory {
                                        memory: MemoryModuleType::JobSite,
                                        speed_multiplier: 0.5,
                                        close_enough: 1,
                                        too_far: 9,
                                    },
                                ),
                            ),
                            (
                                5,
                                BehaviorNode::run_one(
                                    vec![],
                                    vec![
                                        (
                                            BehaviorNode::timed(
                                                vec![(
                                                    MemoryModuleType::JobSite,
                                                    MemoryStatus::ValuePresent,
                                                )],
                                                60,
                                                60,
                                                BehaviorKind::WorkAtPoi,
                                            ),
                                            7,
                                        ),
                                        (
                                            BehaviorNode::one_shot(
                                                vec![
                                                    (
                                                        MemoryModuleType::WalkTarget,
                                                        MemoryStatus::ValueAbsent,
                                                    ),
                                                    (
                                                        MemoryModuleType::JobSite,
                                                        MemoryStatus::ValuePresent,
                                                    ),
                                                ],
                                                BehaviorKind::StrollAroundPoi {
                                                    memory: MemoryModuleType::JobSite,
                                                    speed_multiplier: 0.4,
                                                    max_dist: 4,
                                                },
                                            ),
                                            2,
                                        ),
                                    ],
                                ),
                            ),
                            (
                                99,
                                BehaviorNode::one_shot(
                                    vec![],
                                    BehaviorKind::UpdateActivityFromSchedule,
                                ),
                            ),
                        ],
                        vec![(MemoryModuleType::JobSite, MemoryStatus::ValuePresent)],
                        vec![],
                    );
                }
                brain.add_activity_behaviors(
                    Activity::Meet,
                    vec![
                        (
                            2,
                            BehaviorNode::one_shot(
                                vec![
                                    (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
                                    (MemoryModuleType::MeetingPoint, MemoryStatus::ValuePresent),
                                ],
                                BehaviorKind::StrollAroundPoi {
                                    memory: MemoryModuleType::MeetingPoint,
                                    speed_multiplier: 0.4,
                                    max_dist: 40,
                                },
                            ),
                        ),
                        (
                            99,
                            BehaviorNode::one_shot(
                                vec![],
                                BehaviorKind::UpdateActivityFromSchedule,
                            ),
                        ),
                    ],
                    vec![(MemoryModuleType::MeetingPoint, MemoryStatus::ValuePresent)],
                    vec![],
                );
                brain.add_activity_behaviors(
                    Activity::Rest,
                    vec![
                        (
                            2,
                            BehaviorNode::one_shot(
                                vec![
                                    (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
                                    (MemoryModuleType::Home, MemoryStatus::ValuePresent),
                                ],
                                BehaviorKind::SetWalkTargetFromBlockMemory {
                                    memory: MemoryModuleType::Home,
                                    speed_multiplier: 0.5,
                                    close_enough: 1,
                                    too_far: 150,
                                },
                            ),
                        ),
                        (
                            3,
                            BehaviorNode::timed(
                                vec![(MemoryModuleType::Home, MemoryStatus::ValuePresent)],
                                60,
                                60,
                                BehaviorKind::SleepInBed,
                            ),
                        ),
                        (
                            99,
                            BehaviorNode::one_shot(
                                vec![],
                                BehaviorKind::UpdateActivityFromSchedule,
                            ),
                        ),
                    ],
                    vec![],
                    vec![],
                );
                brain.add_activity_behaviors(
                    Activity::Idle,
                    vec![
                        (
                            2,
                            BehaviorNode::run_one(
                                vec![(MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent)],
                                vec![
                                    (
                                        BehaviorNode::one_shot(
                                            vec![(
                                                MemoryModuleType::WalkTarget,
                                                MemoryStatus::ValueAbsent,
                                            )],
                                            BehaviorKind::RandomStroll {
                                                speed_multiplier: 0.5,
                                                swim: false,
                                            },
                                        ),
                                        2,
                                    ),
                                    (
                                        BehaviorNode::timed(
                                            vec![],
                                            30,
                                            60,
                                            BehaviorKind::DoNothing,
                                        ),
                                        2,
                                    ),
                                ],
                            ),
                        ),
                        (
                            99,
                            BehaviorNode::one_shot(
                                vec![],
                                BehaviorKind::UpdateActivityFromSchedule,
                            ),
                        ),
                    ],
                    vec![],
                    vec![],
                );
                brain.add_activity_behaviors(
                    Activity::Panic,
                    vec![
                        (
                            1,
                            BehaviorNode::timed(
                                vec![],
                                60,
                                60,
                                BehaviorKind::AnimalPanic {
                                    speed_multiplier: 0.75,
                                },
                            ),
                        ),
                        (
                            99,
                            BehaviorNode::one_shot(
                                vec![],
                                BehaviorKind::UpdateActivityFromSchedule,
                            ),
                        ),
                    ],
                    vec![],
                    vec![],
                );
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
            MobKind::Piglin | super::ai::PIGLIN_BRUTE => {
                use MemoryModuleType as Mem;
                use MemoryStatus::{ValueAbsent, ValuePresent};
                let brute = kind == super::ai::PIGLIN_BRUTE;
                let mut brain = Self::default();
                let sensors: &[_] = if brute {
                    &[
                        SensorType::NearestLivingEntities,
                        SensorType::NearestPlayers,
                        SensorType::NearestItems,
                        SensorType::HurtBy,
                        SensorType::PiglinBruteSpecificSensor,
                    ]
                } else {
                    &[
                        SensorType::NearestLivingEntities,
                        SensorType::NearestPlayers,
                        SensorType::NearestItems,
                        SensorType::HurtBy,
                        SensorType::PiglinSpecificSensor,
                    ]
                };
                for &sensor in sensors {
                    brain.add_sensor(sensor, random.as_deref_mut());
                }
                for mem in [
                    Mem::WalkTarget,
                    Mem::LookTarget,
                    Mem::Path,
                    Mem::CantReachWalkTargetSince,
                    Mem::AttackTarget,
                    Mem::AngryAt,
                    Mem::NearestVisibleNemesis,
                    Mem::NearbyAdultPiglins,
                    Mem::NearestVisibleAdultPiglins,
                ] {
                    brain.register_memory(mem);
                }
                if brute {
                    brain.register_memory(Mem::Home);
                } else {
                    for mem in [
                        Mem::AvoidTarget,
                        Mem::UniversalAnger,
                        Mem::AdmiringItem,
                        Mem::AdmiringDisabled,
                        Mem::HuntedRecently,
                        Mem::CelebrateLocation,
                        Mem::Dancing,
                        Mem::AteRecently,
                        Mem::RideTarget,
                        Mem::NearestVisibleHuntableHoglin,
                        Mem::NearestVisibleBabyHoglin,
                        Mem::NearestTargetablePlayerNotWearingGold,
                        Mem::NearestPlayerHoldingWantedItem,
                        Mem::VisibleAdultPiglinCount,
                        Mem::VisibleAdultHoglinCount,
                        Mem::NearestVisibleZombified,
                        Mem::NearestRepellent,
                        Mem::NearestVisibleWantedItem,
                    ] {
                        brain.register_memory(mem);
                    }
                }
                brain.add_activity_behaviors(
                    Activity::Core,
                    vec![
                        (
                            0,
                            BehaviorNode::timed(
                                vec![(Mem::LookTarget, ValuePresent)],
                                45,
                                90,
                                BehaviorKind::LookAtTargetSink,
                            ),
                        ),
                        (
                            0,
                            BehaviorNode::timed(
                                vec![
                                    (Mem::CantReachWalkTargetSince, MemoryStatus::Registered),
                                    (Mem::Path, ValueAbsent),
                                    (Mem::WalkTarget, ValuePresent),
                                ],
                                150,
                                250,
                                BehaviorKind::MoveToTargetSink {
                                    remaining_cooldown: 0,
                                    last_target: None,
                                    speed_modifier: 1.0,
                                },
                            ),
                        ),
                    ],
                    vec![],
                    vec![],
                );
                brain.register_activity(
                    Activity::Fight,
                    vec![(Mem::AttackTarget, ValuePresent)],
                    vec![],
                );
                if !brute {
                    brain.register_activity(
                        Activity::AdmireItem,
                        vec![(Mem::AdmiringItem, ValuePresent)],
                        vec![],
                    );
                    brain.register_activity(
                        Activity::Avoid,
                        vec![(Mem::AvoidTarget, ValuePresent)],
                        vec![],
                    );
                    brain.register_activity(
                        Activity::Celebrate,
                        vec![(Mem::CelebrateLocation, ValuePresent)],
                        vec![],
                    );
                    brain.register_activity(
                        Activity::Ride,
                        vec![(Mem::RideTarget, ValuePresent)],
                        vec![],
                    );
                }
                let mut idle = Vec::new();
                if brute {
                    idle.push((
                        1,
                        BehaviorNode::one_shot(
                            vec![(Mem::WalkTarget, ValueAbsent), (Mem::Home, ValuePresent)],
                            BehaviorKind::SetWalkTargetFromBlockMemory {
                                memory: Mem::Home,
                                speed_multiplier: 0.6,
                                close_enough: 2,
                                too_far: 100,
                            },
                        ),
                    ));
                }
                idle.push((
                    2,
                    BehaviorNode::run_one(
                        vec![(Mem::WalkTarget, ValueAbsent)],
                        vec![
                            (
                                BehaviorNode::one_shot(
                                    vec![(Mem::WalkTarget, ValueAbsent)],
                                    BehaviorKind::RandomStroll {
                                        speed_multiplier: 0.6,
                                        swim: false,
                                    },
                                ),
                                2,
                            ),
                            (
                                BehaviorNode::timed(vec![], 30, 60, BehaviorKind::DoNothing),
                                1,
                            ),
                        ],
                    ),
                ));
                brain.add_activity_behaviors(Activity::Idle, idle, vec![], vec![]);
                brain.use_default_activity();
                Some(brain)
            }
            super::ai::HOGLIN | super::ai::ZOGLIN => {
                use MemoryModuleType as Mem;
                use MemoryStatus::{ValueAbsent, ValuePresent};
                let zoglin = kind == super::ai::ZOGLIN;
                let mut brain = Self::default();
                let sensors: &[_] = if zoglin {
                    &[
                        SensorType::NearestLivingEntities,
                        SensorType::NearestPlayers,
                    ]
                } else {
                    &[
                        SensorType::NearestLivingEntities,
                        SensorType::NearestPlayers,
                        SensorType::NearestAdult,
                        SensorType::HoglinSpecificSensor,
                    ]
                };
                for &sensor in sensors {
                    brain.add_sensor(sensor, random.as_deref_mut());
                }
                for mem in [
                    Mem::WalkTarget,
                    Mem::LookTarget,
                    Mem::Path,
                    Mem::CantReachWalkTargetSince,
                    Mem::AttackTarget,
                ] {
                    brain.register_memory(mem);
                }
                if !zoglin {
                    for mem in [Mem::AvoidTarget, Mem::BreedTarget, Mem::Pacified] {
                        brain.register_memory(mem);
                    }
                }
                brain.add_activity_behaviors(
                    Activity::Core,
                    vec![
                        (
                            0,
                            BehaviorNode::timed(
                                vec![(Mem::LookTarget, ValuePresent)],
                                45,
                                90,
                                BehaviorKind::LookAtTargetSink,
                            ),
                        ),
                        (
                            0,
                            BehaviorNode::timed(
                                vec![
                                    (Mem::CantReachWalkTargetSince, MemoryStatus::Registered),
                                    (Mem::Path, ValueAbsent),
                                    (Mem::WalkTarget, ValuePresent),
                                ],
                                150,
                                250,
                                BehaviorKind::MoveToTargetSink {
                                    remaining_cooldown: 0,
                                    last_target: None,
                                    speed_modifier: 1.0,
                                },
                            ),
                        ),
                    ],
                    vec![],
                    vec![],
                );
                let mut fight = Vec::new();
                if !zoglin {
                    fight.push((
                        0,
                        BehaviorNode::timed(
                            vec![(Mem::NearestVisibleLivingEntities, ValuePresent)],
                            110,
                            110,
                            BehaviorKind::AnimalMakeLove { due: 0 },
                        ),
                    ));
                }
                brain.add_activity_behaviors(
                    Activity::Fight,
                    fight,
                    vec![(Mem::AttackTarget, ValuePresent)],
                    vec![],
                );
                if !zoglin {
                    brain.add_activity_behaviors(
                        Activity::Avoid,
                        vec![(
                            2,
                            BehaviorNode::run_one(
                                vec![(Mem::WalkTarget, ValueAbsent)],
                                vec![
                                    (
                                        BehaviorNode::one_shot(
                                            vec![(Mem::WalkTarget, ValueAbsent)],
                                            BehaviorKind::RandomStroll {
                                                speed_multiplier: 0.4,
                                                swim: false,
                                            },
                                        ),
                                        2,
                                    ),
                                    (
                                        BehaviorNode::timed(
                                            vec![],
                                            30,
                                            60,
                                            BehaviorKind::DoNothing,
                                        ),
                                        1,
                                    ),
                                ],
                            ),
                        )],
                        vec![(Mem::AvoidTarget, ValuePresent)],
                        vec![],
                    );
                }
                let mut idle = Vec::new();
                if !zoglin {
                    idle.push((
                        0,
                        BehaviorNode::timed(
                            vec![(Mem::NearestVisibleLivingEntities, ValuePresent)],
                            110,
                            110,
                            BehaviorKind::AnimalMakeLove { due: 0 },
                        ),
                    ));
                }
                idle.push((
                    1,
                    BehaviorNode::one_shot(
                        vec![(Mem::LookTarget, ValueAbsent)],
                        BehaviorKind::SetEntityLookTargetSometimes {
                            max_dist: 8.0,
                            min_interval: 30,
                            max_interval: 60,
                            ticks_until_next: 0,
                        },
                    ),
                ));
                idle.push((
                    2,
                    BehaviorNode::run_one(
                        vec![(Mem::WalkTarget, ValueAbsent)],
                        vec![
                            (
                                BehaviorNode::one_shot(
                                    vec![(Mem::WalkTarget, ValueAbsent)],
                                    BehaviorKind::RandomStroll {
                                        speed_multiplier: 0.4,
                                        swim: false,
                                    },
                                ),
                                2,
                            ),
                            (
                                BehaviorNode::one_shot(
                                    vec![
                                        (Mem::WalkTarget, ValueAbsent),
                                        (Mem::LookTarget, ValuePresent),
                                    ],
                                    BehaviorKind::SetWalkTargetFromLookTarget {
                                        speed_multiplier: 0.4,
                                        close_enough: 3,
                                    },
                                ),
                                2,
                            ),
                            (
                                BehaviorNode::timed(vec![], 30, 60, BehaviorKind::DoNothing),
                                1,
                            ),
                        ],
                    ),
                ));
                brain.add_activity_behaviors(Activity::Idle, idle, vec![], vec![]);
                brain.use_default_activity();
                Some(brain)
            }
            super::ai::FROG
            | super::ai::TADPOLE
            | super::ai::COPPER_GOLEM
            | super::ai::CAMEL
            | super::ai::CAMEL_HUSK
            | super::ai::HAPPY_GHAST
            | super::ai::ALLAY
            | super::ai::SNIFFER
            | super::ai::GOAT
            | super::ai::ARMADILLO
            | super::ai::AXOLOTL
            | super::ai::NAUTILUS
            | super::ai::ZOMBIE_NAUTILUS => {
                let tadpole = kind == super::ai::TADPOLE;
                let axolotl = kind == super::ai::AXOLOTL;
                let shell = kind.is_nautilus();
                let mut brain = Self::default();
                let goat = kind == super::ai::GOAT;
                let sniffer = kind == super::ai::SNIFFER;
                let camel = kind.is_camel();
                let happy_ghast = kind == super::ai::HAPPY_GHAST;
                let land = goat || sniffer || camel || happy_ghast || kind == super::ai::ARMADILLO;
                let allay = kind == super::ai::ALLAY;
                let copper = kind == super::ai::COPPER_GOLEM;
                let sensors: &[_] = if copper {
                    &[SensorType::HurtBy, SensorType::NearestLivingEntities]
                } else if allay {
                    &[
                        SensorType::NearestLivingEntities,
                        SensorType::NearestItems,
                        SensorType::HurtBy,
                    ]
                } else if happy_ghast {
                    &[
                        SensorType::NearestLivingEntities,
                        SensorType::HurtBy,
                        SensorType::FoodTemptations,
                        SensorType::NearestAdult,
                        SensorType::NearestPlayers,
                    ]
                } else if goat || sniffer || camel {
                    &[
                        SensorType::NearestLivingEntities,
                        SensorType::NearestAdult,
                        SensorType::HurtBy,
                        SensorType::FoodTemptations,
                    ]
                } else if land {
                    &[
                        SensorType::NearestLivingEntities,
                        SensorType::HurtBy,
                        SensorType::FoodTemptations,
                        SensorType::NearestAdult,
                        SensorType::ArmadilloScareDetected,
                    ]
                } else if axolotl {
                    &[
                        SensorType::NearestLivingEntities,
                        SensorType::NearestAdult,
                        SensorType::HurtBy,
                        SensorType::FoodTemptations,
                        SensorType::AxolotlAttackables,
                    ]
                } else if shell {
                    &[
                        SensorType::NearestLivingEntities,
                        SensorType::NearestAdult,
                        SensorType::NearestPlayers,
                        SensorType::HurtBy,
                        SensorType::NautilusTemptations,
                    ]
                } else if tadpole {
                    &[
                        SensorType::NearestLivingEntities,
                        SensorType::NearestPlayers,
                        SensorType::HurtBy,
                        SensorType::FrogTemptations,
                    ]
                } else {
                    &[
                        SensorType::NearestLivingEntities,
                        SensorType::HurtBy,
                        SensorType::FrogAttackables,
                        SensorType::FrogTemptations,
                        SensorType::IsInWater,
                    ]
                };
                for &sensor in sensors {
                    brain.add_sensor(sensor, random.as_deref_mut());
                }
                for mem in [
                    MemoryModuleType::WalkTarget,
                    MemoryModuleType::LookTarget,
                    MemoryModuleType::Path,
                    MemoryModuleType::CantReachWalkTargetSince,
                    MemoryModuleType::TemptationCooldownTicks,
                    MemoryModuleType::IsPanicking,
                ] {
                    brain.register_memory(mem);
                }
                let mut core = vec![
                    (
                        0,
                        BehaviorNode::timed(
                            vec![],
                            100,
                            120,
                            BehaviorKind::AnimalPanic {
                                speed_multiplier: if camel {
                                    4.0
                                } else if copper {
                                    1.5
                                } else if allay {
                                    2.5
                                } else if shell {
                                    1.6
                                } else {
                                    2.0
                                },
                            },
                        ),
                    ),
                    (
                        0,
                        BehaviorNode::timed(
                            vec![(MemoryModuleType::LookTarget, MemoryStatus::ValuePresent)],
                            45,
                            90,
                            BehaviorKind::LookAtTargetSink,
                        ),
                    ),
                    (
                        0,
                        BehaviorNode::timed(
                            vec![
                                (
                                    MemoryModuleType::CantReachWalkTargetSince,
                                    MemoryStatus::Registered,
                                ),
                                (MemoryModuleType::Path, MemoryStatus::ValueAbsent),
                                (MemoryModuleType::WalkTarget, MemoryStatus::ValuePresent),
                            ],
                            150,
                            250,
                            BehaviorKind::MoveToTargetSink {
                                remaining_cooldown: 0,
                                last_target: None,
                                speed_modifier: 1.0,
                            },
                        ),
                    ),
                    (
                        0,
                        BehaviorNode::timed(
                            vec![(
                                MemoryModuleType::TemptationCooldownTicks,
                                MemoryStatus::ValuePresent,
                            )],
                            60,
                            60,
                            BehaviorKind::CountDownCooldownTicks {
                                memory: MemoryModuleType::TemptationCooldownTicks,
                            },
                        ),
                    ),
                ];
                if allay || copper {
                    use MemoryModuleType as Mem;
                    let (extra, timers) = if copper {
                        (
                            [
                                Mem::VisitedBlockPositions,
                                Mem::UnreachableTransportBlockPositions,
                            ],
                            [Mem::GazeCooldownTicks, Mem::TransportItemsCooldownTicks],
                        )
                    } else {
                        (
                            [Mem::LikedPlayer, Mem::LikedNoteblockPosition],
                            [
                                Mem::LikedNoteblockCooldownTicks,
                                Mem::ItemPickupCooldownTicks,
                            ],
                        )
                    };
                    for m in extra {
                        brain.register_memory(m);
                    }
                    for memory in timers {
                        core.push((
                            0,
                            BehaviorNode::timed(
                                vec![(memory, MemoryStatus::ValuePresent)],
                                60,
                                60,
                                BehaviorKind::CountDownCooldownTicks { memory },
                            ),
                        ));
                    }
                    brain.add_activity_behaviors(Activity::Core, core, vec![], vec![]);
                    brain.register_activity(Activity::Idle, vec![], vec![]);
                    brain.use_default_activity();
                    return Some(brain);
                }
                if axolotl || kind == super::ai::ZOMBIE_NAUTILUS {
                    core.remove(0);
                }
                if axolotl || shell {
                    use MemoryModuleType as Mem;
                    use MemoryStatus::{ValueAbsent, ValuePresent};
                    brain.register_memory(Mem::BreedTarget);
                    let mut fight = vec![(Mem::AttackTarget, ValuePresent)];
                    if axolotl {
                        brain.register_memory(Mem::HasHuntingCooldown);
                        brain.register_activity(
                            Activity::PlayDead,
                            vec![(Mem::PlayDeadTicks, ValuePresent)],
                            vec![Mem::PlayDeadTicks],
                        );
                    } else {
                        brain.register_memory(Mem::AngryAt);
                        for memory in [Mem::ChargeCooldownTicks, Mem::AttackTargetCooldown] {
                            core.push((
                                0,
                                BehaviorNode::timed(
                                    vec![(memory, ValuePresent)],
                                    60,
                                    60,
                                    BehaviorKind::CountDownCooldownTicks { memory },
                                ),
                            ));
                        }
                        fight.extend([
                            (Mem::TemptingPlayer, ValueAbsent),
                            (Mem::BreedTarget, ValueAbsent),
                            (Mem::ChargeCooldownTicks, ValueAbsent),
                        ]);
                    }
                    brain.register_activity(Activity::Fight, fight, vec![Mem::AttackTarget]);
                } else if sniffer {
                    use MemoryModuleType as Mem;
                    use MemoryStatus::{ValueAbsent, ValuePresent};
                    for m in [
                        Mem::SnifferExploredPositions,
                        Mem::SniffCooldown,
                        Mem::SnifferHappy,
                        Mem::BreedTarget,
                    ] {
                        brain.register_memory(m);
                    }
                    brain.register_activity(
                        Activity::Dig,
                        vec![
                            (Mem::SnifferDigging, ValuePresent),
                            (Mem::WalkTarget, ValueAbsent),
                            (Mem::IsPanicking, ValueAbsent),
                        ],
                        vec![],
                    );
                    brain.register_activity(
                        Activity::Sniff,
                        vec![
                            (Mem::SnifferSniffingTarget, ValuePresent),
                            (Mem::WalkTarget, ValuePresent),
                            (Mem::IsPanicking, ValueAbsent),
                        ],
                        vec![],
                    );
                } else if goat {
                    use MemoryModuleType as Mem;
                    use MemoryStatus::{ValueAbsent, ValuePresent};
                    brain.register_memory(Mem::RamTarget);
                    brain.register_memory(Mem::LongJumpMidJump);
                    for memory in [Mem::RamCooldownTicks, Mem::LongJumpCooldownTicks] {
                        core.push((
                            0,
                            BehaviorNode::timed(
                                vec![(memory, ValuePresent)],
                                60,
                                60,
                                BehaviorKind::CountDownCooldownTicks { memory },
                            ),
                        ));
                    }
                    brain.register_activity(
                        Activity::Ram,
                        vec![
                            (Mem::TemptingPlayer, ValueAbsent),
                            (Mem::BreedTarget, ValueAbsent),
                            (Mem::RamCooldownTicks, ValueAbsent),
                        ],
                        vec![],
                    );
                    brain.add_activity_behaviors(
                        Activity::LongJump,
                        vec![
                            (
                                0,
                                BehaviorNode::timed(
                                    vec![(Mem::LongJumpMidJump, ValuePresent)],
                                    100,
                                    100,
                                    BehaviorKind::LongJumpMidJump {
                                        min_cooldown: 600,
                                        max_cooldown: 1200,
                                    },
                                ),
                            ),
                            (
                                1,
                                BehaviorNode::timed(
                                    vec![(Mem::LongJumpCooldownTicks, ValueAbsent)],
                                    200,
                                    200,
                                    BehaviorKind::GoatLongJump(Box::default()),
                                ),
                            ),
                        ],
                        vec![
                            (Mem::TemptingPlayer, ValueAbsent),
                            (Mem::BreedTarget, ValueAbsent),
                            (Mem::WalkTarget, ValueAbsent),
                            (Mem::LongJumpCooldownTicks, ValueAbsent),
                        ],
                        vec![],
                    );
                } else if happy_ghast {
                    brain.register_activity(
                        Activity::Panic,
                        vec![(MemoryModuleType::IsPanicking, MemoryStatus::ValuePresent)],
                        vec![],
                    );
                } else if camel {
                    brain.register_memory(MemoryModuleType::BreedTarget);
                    brain.register_memory(MemoryModuleType::GazeCooldownTicks);
                    core.push((
                        0,
                        BehaviorNode::timed(
                            vec![(
                                MemoryModuleType::GazeCooldownTicks,
                                MemoryStatus::ValuePresent,
                            )],
                            60,
                            60,
                            BehaviorKind::CountDownCooldownTicks {
                                memory: MemoryModuleType::GazeCooldownTicks,
                            },
                        ),
                    ));
                } else if land {
                    brain.register_memory(MemoryModuleType::BreedTarget);
                    brain.register_activity(
                        Activity::Panic,
                        vec![(
                            MemoryModuleType::DangerDetectedRecently,
                            MemoryStatus::ValuePresent,
                        )],
                        vec![],
                    );
                } else if !tadpole {
                    for mem in [
                        MemoryModuleType::AttackTarget,
                        MemoryModuleType::BreedTarget,
                        MemoryModuleType::LongJumpCooldownTicks,
                        MemoryModuleType::LongJumpMidJump,
                        MemoryModuleType::IsPregnant,
                    ] {
                        brain.register_memory(mem);
                    }
                    core.push((
                        0,
                        BehaviorNode::timed(
                            vec![(
                                MemoryModuleType::LongJumpCooldownTicks,
                                MemoryStatus::ValuePresent,
                            )],
                            60,
                            60,
                            BehaviorKind::CountDownCooldownTicks {
                                memory: MemoryModuleType::LongJumpCooldownTicks,
                            },
                        ),
                    ));
                }
                brain.add_activity_behaviors(Activity::Core, core, vec![], vec![]);
                if land || tadpole || shell || axolotl {
                    if (land && kind != super::ai::CAMEL_HUSK && kind != super::ai::HAPPY_GHAST)
                        || kind == super::ai::NAUTILUS
                        || axolotl
                    {
                        brain.add_activity_behaviors(
                            Activity::Idle,
                            vec![(
                                0,
                                BehaviorNode::timed(
                                    vec![(
                                        MemoryModuleType::NearestVisibleLivingEntities,
                                        MemoryStatus::ValuePresent,
                                    )],
                                    110,
                                    110,
                                    BehaviorKind::AnimalMakeLove { due: 0 },
                                ),
                            )],
                            vec![],
                            vec![],
                        );
                    }
                    brain.add_activity_behaviors(
                        Activity::Idle,
                        vec![
                            (
                                0,
                                BehaviorNode::one_shot(
                                    vec![(MemoryModuleType::LookTarget, MemoryStatus::ValueAbsent)],
                                    BehaviorKind::SetEntityLookTargetSometimes {
                                        max_dist: 6.0,
                                        min_interval: 30,
                                        max_interval: 60,
                                        ticks_until_next: 0,
                                    },
                                ),
                            ),
                            (
                                1,
                                BehaviorNode::timed(
                                    vec![
                                        (MemoryModuleType::LookTarget, MemoryStatus::Registered),
                                        (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
                                        (
                                            MemoryModuleType::TemptationCooldownTicks,
                                            MemoryStatus::ValueAbsent,
                                        ),
                                        (
                                            MemoryModuleType::TemptingPlayer,
                                            MemoryStatus::ValuePresent,
                                        ),
                                        (MemoryModuleType::IsPanicking, MemoryStatus::ValueAbsent),
                                    ],
                                    1000,
                                    1000,
                                    BehaviorKind::FollowTemptation {
                                        speed_multiplier: match kind {
                                            super::ai::CAMEL | super::ai::CAMEL_HUSK => 2.5,
                                            super::ai::NAUTILUS => 1.3,
                                            super::ai::ZOMBIE_NAUTILUS => 0.9,
                                            super::ai::AXOLOTL => 0.5,
                                            _ => 1.25,
                                        },
                                    },
                                ),
                            ),
                            (
                                2,
                                BehaviorNode::gate(
                                    vec![(MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent)],
                                    vec![],
                                    OrderPolicy::Ordered,
                                    RunningPolicy::TryAll,
                                    vec![
                                        (
                                            BehaviorNode::one_shot(
                                                vec![(
                                                    MemoryModuleType::WalkTarget,
                                                    MemoryStatus::ValueAbsent,
                                                )],
                                                BehaviorKind::RandomStroll {
                                                    speed_multiplier: if camel {
                                                        2.0
                                                    } else if shell || land {
                                                        1.0
                                                    } else {
                                                        0.5
                                                    },
                                                    swim: !land,
                                                },
                                            ),
                                            2,
                                        ),
                                        (
                                            BehaviorNode::one_shot(
                                                vec![
                                                    (
                                                        MemoryModuleType::WalkTarget,
                                                        MemoryStatus::ValueAbsent,
                                                    ),
                                                    (
                                                        MemoryModuleType::LookTarget,
                                                        MemoryStatus::ValuePresent,
                                                    ),
                                                ],
                                                BehaviorKind::SetWalkTargetFromLookTarget {
                                                    speed_multiplier: if camel {
                                                        2.0
                                                    } else if shell || land {
                                                        1.0
                                                    } else {
                                                        0.5
                                                    },
                                                    close_enough: 3,
                                                },
                                            ),
                                            3,
                                        ),
                                        (
                                            BehaviorNode::one_shot(
                                                vec![],
                                                BehaviorKind::TriggerIfInWater,
                                            ),
                                            5,
                                        ),
                                    ],
                                ),
                            ),
                        ],
                        vec![],
                        vec![],
                    );
                    brain.use_default_activity();
                    return Some(brain);
                }
                brain.add_activity_behaviors(
                    Activity::Idle,
                    vec![
                        (
                            0,
                            BehaviorNode::one_shot(
                                vec![(MemoryModuleType::LookTarget, MemoryStatus::ValueAbsent)],
                                BehaviorKind::SetEntityLookTargetSometimes {
                                    max_dist: 6.0,
                                    min_interval: 30,
                                    max_interval: 60,
                                    ticks_until_next: 0,
                                },
                            ),
                        ),
                        (
                            0,
                            BehaviorNode::timed(
                                vec![(
                                    MemoryModuleType::NearestVisibleLivingEntities,
                                    MemoryStatus::ValuePresent,
                                )],
                                110,
                                110,
                                BehaviorKind::AnimalMakeLove { due: 0 },
                            ),
                        ),
                        (
                            1,
                            BehaviorNode::timed(
                                vec![
                                    (MemoryModuleType::LookTarget, MemoryStatus::Registered),
                                    (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
                                    (
                                        MemoryModuleType::TemptationCooldownTicks,
                                        MemoryStatus::ValueAbsent,
                                    ),
                                    (MemoryModuleType::TemptingPlayer, MemoryStatus::ValuePresent),
                                    (MemoryModuleType::IsPanicking, MemoryStatus::ValueAbsent),
                                ],
                                1000,
                                1000,
                                BehaviorKind::FollowTemptation {
                                    speed_multiplier: 1.25,
                                },
                            ),
                        ),
                        (
                            2,
                            BehaviorNode::one_shot(
                                vec![
                                    (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
                                    (
                                        MemoryModuleType::CantReachWalkTargetSince,
                                        MemoryStatus::Registered,
                                    ),
                                ],
                                BehaviorKind::StartAttacking {
                                    only_when_not_breeding: true,
                                },
                            ),
                        ),
                        (
                            3,
                            BehaviorNode::one_shot(
                                vec![
                                    (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
                                    (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
                                    (MemoryModuleType::LookTarget, MemoryStatus::Registered),
                                ],
                                BehaviorKind::TryFindLand {
                                    range: 6,
                                    speed_multiplier: 1.0,
                                    next_start_tick: 0,
                                },
                            ),
                        ),
                        (
                            4,
                            BehaviorNode::run_one(
                                vec![(MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent)],
                                vec![
                                    (
                                        BehaviorNode::one_shot(
                                            vec![(
                                                MemoryModuleType::WalkTarget,
                                                MemoryStatus::ValueAbsent,
                                            )],
                                            BehaviorKind::RandomStroll {
                                                speed_multiplier: 1.0,
                                                swim: false,
                                            },
                                        ),
                                        1,
                                    ),
                                    (
                                        BehaviorNode::one_shot(
                                            vec![
                                                (
                                                    MemoryModuleType::WalkTarget,
                                                    MemoryStatus::ValueAbsent,
                                                ),
                                                (
                                                    MemoryModuleType::LookTarget,
                                                    MemoryStatus::ValuePresent,
                                                ),
                                            ],
                                            BehaviorKind::SetWalkTargetFromLookTarget {
                                                speed_multiplier: 1.0,
                                                close_enough: 3,
                                            },
                                        ),
                                        1,
                                    ),
                                    (
                                        BehaviorNode::timed(
                                            vec![(
                                                MemoryModuleType::WalkTarget,
                                                MemoryStatus::ValueAbsent,
                                            )],
                                            100,
                                            100,
                                            BehaviorKind::Croak { croak_counter: 0 },
                                        ),
                                        3,
                                    ),
                                    (
                                        BehaviorNode::one_shot(
                                            vec![],
                                            BehaviorKind::TriggerIfOnGround,
                                        ),
                                        2,
                                    ),
                                ],
                            ),
                        ),
                    ],
                    vec![
                        (MemoryModuleType::LongJumpMidJump, MemoryStatus::ValueAbsent),
                        (MemoryModuleType::IsInWater, MemoryStatus::ValueAbsent),
                    ],
                    vec![],
                );
                brain.add_activity_behaviors(
                    Activity::Swim,
                    vec![
                        (
                            0,
                            BehaviorNode::one_shot(
                                vec![(MemoryModuleType::LookTarget, MemoryStatus::ValueAbsent)],
                                BehaviorKind::SetEntityLookTargetSometimes {
                                    max_dist: 6.0,
                                    min_interval: 30,
                                    max_interval: 60,
                                    ticks_until_next: 0,
                                },
                            ),
                        ),
                        (
                            1,
                            BehaviorNode::timed(
                                vec![
                                    (MemoryModuleType::LookTarget, MemoryStatus::Registered),
                                    (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
                                    (
                                        MemoryModuleType::TemptationCooldownTicks,
                                        MemoryStatus::ValueAbsent,
                                    ),
                                    (MemoryModuleType::TemptingPlayer, MemoryStatus::ValuePresent),
                                    (MemoryModuleType::IsPanicking, MemoryStatus::ValueAbsent),
                                ],
                                1000,
                                1000,
                                BehaviorKind::FollowTemptation {
                                    speed_multiplier: 1.25,
                                },
                            ),
                        ),
                        (
                            2,
                            BehaviorNode::one_shot(
                                vec![
                                    (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
                                    (
                                        MemoryModuleType::CantReachWalkTargetSince,
                                        MemoryStatus::Registered,
                                    ),
                                ],
                                BehaviorKind::StartAttacking {
                                    only_when_not_breeding: true,
                                },
                            ),
                        ),
                        (
                            3,
                            BehaviorNode::one_shot(
                                vec![
                                    (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
                                    (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
                                    (MemoryModuleType::LookTarget, MemoryStatus::Registered),
                                ],
                                BehaviorKind::TryFindLand {
                                    range: 8,
                                    speed_multiplier: 1.5,
                                    next_start_tick: 0,
                                },
                            ),
                        ),
                        (
                            5,
                            BehaviorNode::gate(
                                vec![(MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent)],
                                vec![],
                                OrderPolicy::Ordered,
                                RunningPolicy::TryAll,
                                vec![
                                    (
                                        BehaviorNode::one_shot(
                                            vec![(
                                                MemoryModuleType::WalkTarget,
                                                MemoryStatus::ValueAbsent,
                                            )],
                                            BehaviorKind::RandomStroll {
                                                speed_multiplier: 0.75,
                                                swim: true,
                                            },
                                        ),
                                        1,
                                    ),
                                    (
                                        BehaviorNode::one_shot(
                                            vec![(
                                                MemoryModuleType::WalkTarget,
                                                MemoryStatus::ValueAbsent,
                                            )],
                                            BehaviorKind::RandomStroll {
                                                speed_multiplier: 1.0,
                                                swim: false,
                                            },
                                        ),
                                        1,
                                    ),
                                    (
                                        BehaviorNode::one_shot(
                                            vec![
                                                (
                                                    MemoryModuleType::WalkTarget,
                                                    MemoryStatus::ValueAbsent,
                                                ),
                                                (
                                                    MemoryModuleType::LookTarget,
                                                    MemoryStatus::ValuePresent,
                                                ),
                                            ],
                                            BehaviorKind::SetWalkTargetFromLookTarget {
                                                speed_multiplier: 1.0,
                                                close_enough: 3,
                                            },
                                        ),
                                        1,
                                    ),
                                    (
                                        BehaviorNode::one_shot(
                                            vec![],
                                            BehaviorKind::TriggerIfInWater,
                                        ),
                                        5,
                                    ),
                                ],
                            ),
                        ),
                    ],
                    vec![
                        (MemoryModuleType::LongJumpMidJump, MemoryStatus::ValueAbsent),
                        (MemoryModuleType::IsInWater, MemoryStatus::ValuePresent),
                    ],
                    vec![],
                );
                brain.add_activity_behaviors(
                    Activity::LaySpawn,
                    vec![
                        (
                            0,
                            BehaviorNode::one_shot(
                                vec![(MemoryModuleType::LookTarget, MemoryStatus::ValueAbsent)],
                                BehaviorKind::SetEntityLookTargetSometimes {
                                    max_dist: 6.0,
                                    min_interval: 30,
                                    max_interval: 60,
                                    ticks_until_next: 0,
                                },
                            ),
                        ),
                        (
                            1,
                            BehaviorNode::one_shot(
                                vec![
                                    (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
                                    (
                                        MemoryModuleType::CantReachWalkTargetSince,
                                        MemoryStatus::Registered,
                                    ),
                                ],
                                BehaviorKind::StartAttacking {
                                    only_when_not_breeding: true,
                                },
                            ),
                        ),
                        (
                            2,
                            BehaviorNode::one_shot(
                                vec![
                                    (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
                                    (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
                                    (MemoryModuleType::LookTarget, MemoryStatus::Registered),
                                ],
                                BehaviorKind::TryFindLandNearLiquid {
                                    range: 8,
                                    speed_multiplier: 1.0,
                                    next_start_tick: 0,
                                },
                            ),
                        ),
                        (
                            3,
                            BehaviorNode::one_shot(
                                vec![
                                    (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
                                    (MemoryModuleType::IsPregnant, MemoryStatus::ValuePresent),
                                ],
                                BehaviorKind::TryLaySpawnOnFluidNearLand,
                            ),
                        ),
                        (
                            4,
                            BehaviorNode::run_one(
                                vec![],
                                vec![
                                    (
                                        BehaviorNode::one_shot(
                                            vec![(
                                                MemoryModuleType::WalkTarget,
                                                MemoryStatus::ValueAbsent,
                                            )],
                                            BehaviorKind::RandomStroll {
                                                speed_multiplier: 1.0,
                                                swim: false,
                                            },
                                        ),
                                        2,
                                    ),
                                    (
                                        BehaviorNode::one_shot(
                                            vec![
                                                (
                                                    MemoryModuleType::WalkTarget,
                                                    MemoryStatus::ValueAbsent,
                                                ),
                                                (
                                                    MemoryModuleType::LookTarget,
                                                    MemoryStatus::ValuePresent,
                                                ),
                                            ],
                                            BehaviorKind::SetWalkTargetFromLookTarget {
                                                speed_multiplier: 1.0,
                                                close_enough: 3,
                                            },
                                        ),
                                        1,
                                    ),
                                    (
                                        BehaviorNode::timed(
                                            vec![(
                                                MemoryModuleType::WalkTarget,
                                                MemoryStatus::ValueAbsent,
                                            )],
                                            100,
                                            100,
                                            BehaviorKind::Croak { croak_counter: 0 },
                                        ),
                                        2,
                                    ),
                                    (
                                        BehaviorNode::one_shot(
                                            vec![],
                                            BehaviorKind::TriggerIfOnGround,
                                        ),
                                        1,
                                    ),
                                ],
                            ),
                        ),
                    ],
                    vec![
                        (MemoryModuleType::LongJumpMidJump, MemoryStatus::ValueAbsent),
                        (MemoryModuleType::IsPregnant, MemoryStatus::ValuePresent),
                    ],
                    vec![],
                );
                brain.add_activity_behaviors(
                    Activity::LongJump,
                    vec![
                        (
                            0,
                            BehaviorNode::timed(
                                vec![
                                    (MemoryModuleType::LookTarget, MemoryStatus::Registered),
                                    (
                                        MemoryModuleType::LongJumpMidJump,
                                        MemoryStatus::ValuePresent,
                                    ),
                                ],
                                100,
                                100,
                                BehaviorKind::LongJumpMidJump {
                                    min_cooldown: 100,
                                    max_cooldown: 140,
                                },
                            ),
                        ),
                        (
                            1,
                            BehaviorNode::timed(
                                vec![
                                    (MemoryModuleType::LookTarget, MemoryStatus::Registered),
                                    (
                                        MemoryModuleType::LongJumpCooldownTicks,
                                        MemoryStatus::ValueAbsent,
                                    ),
                                ],
                                200,
                                200,
                                BehaviorKind::LongJumpToPreferredBlock {
                                    min_cooldown: 100,
                                    max_cooldown: 140,
                                    max_height: 2,
                                    max_width: 4,
                                    speed_multiplier: 3.5714288,
                                },
                            ),
                        ),
                    ],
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
                brain.add_activity_behaviors(
                    Activity::Tongue,
                    vec![
                        (
                            0,
                            BehaviorNode::one_shot(
                                vec![(MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent)],
                                BehaviorKind::StopAttackingIfTargetInvalid,
                            ),
                        ),
                        (
                            0,
                            BehaviorNode::timed(
                                vec![
                                    (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
                                    (MemoryModuleType::LookTarget, MemoryStatus::Registered),
                                    (MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent),
                                    (MemoryModuleType::IsPanicking, MemoryStatus::ValueAbsent),
                                ],
                                100,
                                100,
                                BehaviorKind::ShootTongue {
                                    phase: TonguePhase::Done,
                                    eat_timer: 0,
                                    calc_path_counter: 0,
                                },
                            ),
                        ),
                    ],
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
    matches!(
        kind,
        MobKind::Villager
            | MobKind::Piglin
            | super::ai::PIGLIN_BRUTE
            | super::ai::HOGLIN
            | super::ai::ZOGLIN
            | super::ai::FROG
            | super::ai::TADPOLE
            | super::ai::COPPER_GOLEM
            | super::ai::CAMEL
            | super::ai::CAMEL_HUSK
            | super::ai::HAPPY_GHAST
            | super::ai::ALLAY
            | super::ai::SNIFFER
            | super::ai::GOAT
            | super::ai::ARMADILLO
            | super::ai::AXOLOTL
            | super::ai::NAUTILUS
            | super::ai::ZOMBIE_NAUTILUS
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_memory_writes_preserve_value_and_expiry() {
        let mut brain = MobBrain::default();
        let ty = MemoryModuleType::AttackTarget;
        assert!(!brain.try_write(ty, MemoryValue::Entity(1), 3));
        brain.register_memory(ty);
        assert!(brain.try_write(ty, MemoryValue::Entity(1), 3));
        brain.set_memory(ty, MemoryValue::EntityList(vec![]));
        brain.set_memory_with_expiry(ty, MemoryValue::Int(1), 7);
        assert_eq!(brain.get_memory(ty), Some(&MemoryValue::Entity(1)));
        assert_eq!(brain.time_until_expiry(ty), Some(3));
    }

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

    #[derive(Default)]
    struct TraceExec {
        events: Vec<String>,
        allow_ids: HashSet<u16>,
        still_use_ids: HashSet<u16>,
    }

    impl BrainExecutor for TraceExec {
        fn run_sensor(&mut self, brain: &mut MobBrain, sensor: SensorType, _game_time: i64) {
            self.events.push(format!("sensor:{sensor:?}"));
            if sensor == SensorType::Dummy {
                brain.set_memory(MemoryModuleType::IsPanicking, MemoryValue::Bool(true));
            }
        }

        fn check_extra_start_conditions(
            &mut self,
            _brain: &mut MobBrain,
            kind: &mut BehaviorKind,
            _game_time: i64,
        ) -> bool {
            match *kind {
                BehaviorKind::Custom(id) => self.allow_ids.contains(&id),
                _ => true,
            }
        }

        fn start_behavior(
            &mut self,
            _brain: &mut MobBrain,
            kind: &mut BehaviorKind,
            _game_time: i64,
            _rng: &mut LegacyRandomSource,
        ) {
            if let BehaviorKind::Custom(id) = *kind {
                self.events.push(format!("+{id}"));
            }
        }

        fn can_still_use(
            &mut self,
            _brain: &mut MobBrain,
            kind: &mut BehaviorKind,
            _game_time: i64,
        ) -> bool {
            match *kind {
                BehaviorKind::Custom(id) => self.still_use_ids.contains(&id),
                _ => false,
            }
        }

        fn tick_behavior(
            &mut self,
            _brain: &mut MobBrain,
            kind: &mut BehaviorKind,
            _game_time: i64,
            _rng: &mut LegacyRandomSource,
        ) {
            if let BehaviorKind::Custom(id) = *kind {
                self.events.push(format!("*{id}"));
            }
        }

        fn stop_behavior(
            &mut self,
            _brain: &mut MobBrain,
            kind: &mut BehaviorKind,
            _game_time: i64,
            _rng: &mut LegacyRandomSource,
        ) {
            if let BehaviorKind::Custom(id) = *kind {
                self.events.push(format!("-{id}"));
            }
        }

        fn trigger_one_shot(
            &mut self,
            _brain: &mut MobBrain,
            kind: &mut BehaviorKind,
            _game_time: i64,
            _rng: &mut LegacyRandomSource,
        ) -> bool {
            match *kind {
                BehaviorKind::Custom(id) if self.allow_ids.contains(&id) => {
                    self.events.push(format!("!{id}"));
                    true
                }
                _ => false,
            }
        }
    }

    #[test]
    fn brain_replays_patched_paper() {
        use std::fmt::Write;
        let mut brain = MobBrain::default();
        let mut exec = TraceExec::default();
        let mut rng = LegacyRandomSource::new(1);
        let mut trace = String::new();
        let panic = MemoryModuleType::IsPanicking;
        let slept = MemoryModuleType::LastSlept;
        brain.register_activity(Activity::Idle, vec![], vec![]);
        brain.register_activity(
            Activity::Panic,
            vec![(panic, MemoryStatus::ValuePresent)],
            vec![slept],
        );
        brain.set_memory_with_expiry(panic, MemoryValue::Bool(true), 2);
        brain.set_memory(slept, MemoryValue::Long(41));
        for t in 0..4 {
            brain.tick_with(t, &mut rng, &mut exec);
            brain.set_active_activity_to_first_valid(&[Activity::Panic, Activity::Idle]);
            writeln!(
                trace,
                "{t} {} {} {}",
                brain.is_active(Activity::Panic),
                brain.time_until_expiry(panic).unwrap(),
                brain.has_memory_value(slept)
            )
            .unwrap();
        }
        assert_eq!(trace, include_str!("../../tests/fixtures/ai/brain.txt"));
    }

    #[test]
    fn brain_tick_order_timeout_one_shot_gate_and_exit_erasure_match_paper() {
        let mut brain = MobBrain::default();
        brain.register_memory(MemoryModuleType::IsPanicking);
        brain.register_memory(MemoryModuleType::AttackTarget);
        brain.register_memory(MemoryModuleType::IsPregnant);
        brain.add_sensor(SensorType::Dummy, None);

        // Priority 0 Core timed behavior (duration=1 -> runs on t=1, t=2, times out on t=3).
        brain.add_activity_behaviors(
            Activity::Core,
            vec![(
                0,
                BehaviorNode::timed(
                    vec![(MemoryModuleType::IsPanicking, MemoryStatus::ValuePresent)],
                    1,
                    1,
                    BehaviorKind::Custom(1),
                ),
            )],
            vec![],
            vec![],
        );
        // Priority 1 Idle gate (ORDERED, RUN_ONE, erases IsPregnant on exit): child 10 blocked, child 11 OneShot.
        brain.add_activity_behaviors(
            Activity::Idle,
            vec![(
                1,
                BehaviorNode::gate(
                    vec![],
                    vec![MemoryModuleType::IsPregnant],
                    OrderPolicy::Ordered,
                    RunningPolicy::RunOne,
                    vec![
                        (BehaviorNode::one_shot(vec![], BehaviorKind::Custom(10)), 1),
                        (BehaviorNode::one_shot(vec![], BehaviorKind::Custom(11)), 1),
                    ],
                ),
            )],
            vec![],
            vec![],
        );
        // Tongue activity erases AttackTarget when stopped.
        brain.add_activity_behaviors(
            Activity::Tongue,
            vec![],
            vec![(MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent)],
            vec![MemoryModuleType::AttackTarget],
        );
        brain.set_memory_with_expiry(MemoryModuleType::AttackTarget, MemoryValue::Entity(42), 0);
        brain.set_memory(MemoryModuleType::IsPregnant, MemoryValue::Unit);

        let mut exec = TraceExec {
            events: Vec::new(),
            allow_ids: [1, 11].into_iter().collect(),
            still_use_ids: [1].into_iter().collect(),
        };
        let mut rng = LegacyRandomSource::new(7);

        // Tick 1:
        // 1. AttackTarget (ttl=0) expires.
        // 2. Dummy sensor fires -> sets IsPanicking=true.
        // 3. Start pass: Core(1) starts (+1), Gate starts -> skips 10, triggers OneShot 11 (!11).
        // 4. Tick pass: Core(1) ticks (*1); Gate ticks OneShot 11 -> stops -> Gate stops and erases IsPregnant!
        brain.tick_with(1, &mut rng, &mut exec);
        assert!(!brain.has_memory_value(MemoryModuleType::AttackTarget));
        assert!(!brain.has_memory_value(MemoryModuleType::IsPregnant));
        assert_eq!(exec.events, vec!["sensor:Dummy", "+1", "!11", "*1"]);

        // Tick 2 (end_timestamp=2 -> 2 > 2 is false): Core(1) still ticks; Gate triggers OneShot 11 again.
        exec.events.clear();
        brain.tick_with(2, &mut rng, &mut exec);
        assert_eq!(exec.events, vec!["!11", "*1"]);

        // Tick 3 (3 > 2 -> timed out!): Core(1) stops (-1) during tick pass.
        exec.events.clear();
        exec.allow_ids.remove(&11);
        brain.tick_with(3, &mut rng, &mut exec);
        assert_eq!(exec.events, vec!["-1"]);

        // Activity switching: enter Tongue, then switch back to Idle -> AttackTarget erased!
        brain.set_memory(MemoryModuleType::AttackTarget, MemoryValue::Entity(88));
        brain.set_active_activity_to_first_valid(&[Activity::Tongue, Activity::Idle]);
        assert!(brain.is_active(Activity::Tongue));
        assert!(brain.is_active(Activity::Core));
        assert!(brain.has_memory_value(MemoryModuleType::AttackTarget));

        brain.set_active_activity(Activity::Idle);
        assert!(brain.is_active(Activity::Idle));
        assert!(!brain.is_active(Activity::Tongue));
        assert!(!brain.has_memory_value(MemoryModuleType::AttackTarget));

        // Weighted ShufflingList favors higher weight (10 vs 1) strongly over 200 draws.
        let mut heavy_first = 0usize;
        for _ in 0..200 {
            let mut list = vec![
                WeightedBehavior {
                    weight: 1,
                    node: BehaviorNode::one_shot(vec![], BehaviorKind::Custom(1)),
                },
                WeightedBehavior {
                    weight: 10,
                    node: BehaviorNode::one_shot(vec![], BehaviorKind::Custom(2)),
                },
            ];
            shuffle_weighted_behaviors(&mut list, &mut rng);
            if matches!(
                list[0].node,
                BehaviorNode::OneShot {
                    kind: BehaviorKind::Custom(2),
                    ..
                }
            ) {
                heavy_first += 1;
            }
        }
        assert!(
            heavy_first > 150,
            "weight 10 vs 1 should pick heavy child ~91% of the time: {heavy_first}/200"
        );

        // Schedule throttle (`SCHEDULE_UPDATE_DELAY = 20`).
        let mut vbrain = MobBrain::for_species(MobKind::Villager, false, None).unwrap();
        vbrain.set_memory(
            MemoryModuleType::JobSite,
            MemoryValue::GlobalPos(GlobalPos::new(
                "minecraft:overworld",
                BlockPos::new(1, 64, 1),
            )),
        );
        vbrain.update_activity_from_schedule(2_500, 100);
        assert_eq!(vbrain.active_non_core_activity(), Some(Activity::Work));
        // Only 20 ticks later (120 - 100 == 20, not > 20): does NOT switch yet.
        vbrain.update_activity_from_schedule(13_000, 120);
        assert_eq!(vbrain.active_non_core_activity(), Some(Activity::Work));
        // 21 ticks later (121 - 100 > 20): switches to Rest!
        vbrain.update_activity_from_schedule(13_000, 121);
        assert_eq!(vbrain.active_non_core_activity(), Some(Activity::Rest));
    }
}
