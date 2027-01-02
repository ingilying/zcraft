//! Compositional `hecs` entity NBT codec (`entity_to_nbt` / `entity_from_nbt`).
//!
//! Each ECS component serializes and deserializes its own NBT keys independently, avoiding
//! monolithic entity structs and keeping persistence extensible as new mob/vehicle components
//! are added.

use uuid::Uuid;

use crate::core::{BlockPos, GameRegistries, Vec3};
use crate::nbt::{NbtCompound, NbtTag};

use super::components::{
    ArmadilloState, ArmadilloTimers, BatState, BoggedState, CubeMobState, CubeSize, EndermiteState,
    HeadEquipment, PhantomState, SulfurCubeState,
};
use super::{
    Ageable, Collider, CreeperState, EntityId, EntityIdentity, EntityKind, HandEquipment,
    ItemBundle, ItemEntityData, ItemStack, LivingStats, MobCombatTarget, MobCore, MobKind,
    MobNavigation, SheepState, Tameable, Transform, Velocity, build_mob_entity,
};

/// Serializes an entity in `hecs::World` to vanilla-style entity NBT (`id`, `Pos`, `Motion`,
/// `Rotation`, `UUID`, plus component-specific keys such as `Health`, `Item`, `powered`,
/// `HandItems`, and ZCraft AI fields).
///
/// Players and transient entities (projectiles, falling blocks, primed TNT, XP orbs, vehicles)
/// return an empty [`NbtCompound`] because they are not saved in chunk entity lists.
pub fn entity_to_nbt(entity: hecs::EntityRef<'_>) -> NbtCompound {
    let mut tag = NbtCompound::new();
    let Some(ident) = entity.get::<&EntityIdentity>() else {
        return tag;
    };
    let type_name = match ident.kind {
        EntityKind::Mob => entity
            .get::<&MobCore>()
            .map(|m| m.mob_kind.entity_type_name()),
        EntityKind::Item => Some("minecraft:item"),
        EntityKind::Player
        | EntityKind::Projectile
        | EntityKind::FallingBlock
        | EntityKind::PrimedTnt
        | EntityKind::ExperienceOrb
        | EntityKind::Vehicle => None,
    };
    let Some(type_name) = type_name else {
        return tag;
    };

    tag.insert("id", NbtTag::String(type_name.to_owned()));
    tag.insert("UUID", NbtTag::IntArray(uuid_to_int_array(ident.uuid)));

    if let Some(tf) = entity.get::<&Transform>() {
        if type_name == "minecraft:parrot" {
            tag.insert("OnGround", NbtTag::Byte(i8::from(tf.on_ground)));
        }
        let p = tf.position;
        tag.insert(
            "Pos",
            NbtTag::List(vec![
                NbtTag::Double(p.x),
                NbtTag::Double(p.y),
                NbtTag::Double(p.z),
            ]),
        );
        tag.insert(
            "Rotation",
            NbtTag::List(vec![NbtTag::Float(tf.yaw), NbtTag::Float(tf.pitch)]),
        );
    }
    if let Some(vel) = entity.get::<&Velocity>() {
        let v = vel.0;
        tag.insert(
            "Motion",
            NbtTag::List(vec![
                NbtTag::Double(v.x),
                NbtTag::Double(v.y),
                NbtTag::Double(v.z),
            ]),
        );
    }
    if let Some(living) = entity.get::<&LivingStats>() {
        tag.insert("Health", NbtTag::Float(living.health));
        if entity
            .get::<&MobCore>()
            .is_some_and(|m| m.mob_kind.aquatic_air().is_some())
        {
            tag.insert("Air", NbtTag::Short(living.air_supply as i16));
        }
    }
    if let Some(item) = entity.get::<&ItemEntityData>() {
        tag.insert("Item", NbtTag::Compound(item.stack.to_nbt()));
        tag.insert(
            "PickupDelay",
            NbtTag::Short(item.pickup_delay_ticks.min(i16::MAX as u16) as i16),
        );
        tag.insert(
            "Age",
            NbtTag::Short(item.age_ticks.min(i16::MAX as u32) as i16),
        );
    }
    if let Some(z) = entity.get::<&super::components::ZombieGoals>() {
        tag.insert("InWaterTime", NbtTag::Int(z.in_water_time));
        tag.insert(
            "DrownedConversionTime",
            NbtTag::Int(z.conversion.unwrap_or(-1)),
        );
        tag.insert("CanBreakDoors", NbtTag::Byte(i8::from(z.can_break_doors)));
    }
    if let Some(v) = entity.get::<&super::components::VillagerState>() {
        let mut vd = NbtCompound::new();
        vd.insert(
            "type",
            NbtTag::String(villager_type_name(v.villager_type).into()),
        );
        vd.insert(
            "profession",
            NbtTag::String(villager_profession_name(v.profession).into()),
        );
        vd.insert("level", NbtTag::Int(v.level));
        tag.insert("VillagerData", NbtTag::Compound(vd));
        tag.insert("Xp", NbtTag::Int(v.xp));
    }
    if let Some(cure) = entity.get::<&super::components::ZombieVillagerCuring>() {
        tag.insert("ConversionTime", NbtTag::Int(cure.conversion_time));
        if let Some(starter) = cure.conversion_starter {
            tag.insert(
                "ConversionPlayer",
                NbtTag::IntArray(uuid_to_int_array(starter)),
            );
        }
    }
    if let Some(em) = entity.get::<&super::components::EndermanState>()
        && let Some(state_id) = em.carried_block
        && let Some(name) = GameRegistries::global().block_name_static_from_state(state_id)
    {
        let mut carried = NbtCompound::new();
        carried.insert("Name", NbtTag::String(name.into()));
        tag.insert("carriedBlockState", NbtTag::Compound(carried));
    }
    if let Some(creeper) = entity.get::<&CreeperState>() {
        tag.insert("Fuse", NbtTag::Short(creeper.max_fuse as i16));
        tag.insert(
            "ExplosionRadius",
            NbtTag::Byte(creeper.explosion_radius as i8),
        );
        tag.insert("ignited", NbtTag::Byte(i8::from(creeper.ignited)));
        tag.insert("powered", NbtTag::Byte(i8::from(creeper.powered)));
    }
    if let Some(head) = entity.get::<&HeadEquipment>()
        && !head.0.is_empty()
    {
        let mut equipment = NbtCompound::new();
        equipment.insert("head", NbtTag::Compound(head.0.to_nbt()));
        tag.insert("equipment", NbtTag::Compound(equipment));
    }
    if let Some(c) = entity.get::<&super::components::CopperState>() {
        tag.insert("next_weather_age", NbtTag::Long(c.next_weather));
        tag.insert(
            "weather_state",
            NbtTag::String(super::components::CopperState::WEATHER[c.weather as usize].to_owned()),
        );
    }
    if let Some(c) = entity.get::<&super::components::CamelState>() {
        tag.insert("LastPoseTick", NbtTag::Long(c.last_pose_tick));
    }
    if let Some(g) = entity.get::<&super::components::HappyGhastState>() {
        tag.insert("still_timeout", NbtTag::Int(g.still_timeout));
        if let Some(harness) = &g.harness
            && !harness.is_empty()
        {
            let mut equipment = tag.get_compound("equipment").cloned().unwrap_or_default();
            equipment.insert("body", NbtTag::Compound(harness.to_nbt()));
            tag.insert("equipment", NbtTag::Compound(equipment));
        }
    }
    if let Some(p) = entity.get::<&super::components::PiglinState>() {
        tag.insert(
            "IsImmuneToZombification",
            NbtTag::Byte(i8::from(p.immune_to_zombification)),
        );
        tag.insert("TimeInOverworld", NbtTag::Int(p.time_in_overworld));
        if entity
            .get::<&super::MobCore>()
            .is_some_and(|c| c.mob_kind == super::MobKind::Piglin)
        {
            tag.insert("CannotHunt", NbtTag::Byte(i8::from(p.cannot_hunt)));
            tag.insert(
                "Inventory",
                NbtTag::List(
                    p.inventory
                        .iter()
                        .filter(|s| !s.is_empty())
                        .map(|s| NbtTag::Compound(s.to_nbt()))
                        .collect(),
                ),
            );
        }
    }
    if let Some(h) = entity.get::<&super::components::HoglinState>() {
        tag.insert(
            "IsImmuneToZombification",
            NbtTag::Byte(i8::from(h.immune_to_zombification)),
        );
        tag.insert("TimeInOverworld", NbtTag::Int(h.time_in_overworld));
        tag.insert("CannotBeHunted", NbtTag::Byte(i8::from(h.cannot_be_hunted)));
    }
    if let Some(a) = entity.get::<&super::components::AllayState>() {
        tag.insert("DuplicationCooldown", NbtTag::Long(a.cooldown));
        tag.insert(
            "Inventory",
            NbtTag::List(if a.cargo.is_empty() {
                vec![]
            } else {
                vec![NbtTag::Compound(a.cargo.to_nbt())]
            }),
        );
    }
    if let Some(hand) = entity.get::<&HandEquipment>() {
        tag.insert(
            "HandItems",
            NbtTag::List(vec![
                NbtTag::Compound(hand.main_hand.to_nbt()),
                NbtTag::Compound(hand.off_hand.to_nbt()),
            ]),
        );
    }
    if let Some(sheep) = entity.get::<&SheepState>()
        && sheep.sheared
    {
        tag.insert("Sheared", NbtTag::Byte(1));
    }
    if let Some(age) = entity.get::<&Ageable>() {
        if age.age_locked {
            tag.insert("AgeLocked", NbtTag::Byte(1));
        }
        if age.love_ticks > 0 {
            tag.insert("InLove", NbtTag::Int(i32::from(age.love_ticks)));
        }
        if entity
            .get::<&MobCore>()
            .is_some_and(|c| c.mob_kind.uses_zombie_baby_nbt())
        {
            if age.is_baby {
                tag.insert("IsBaby", NbtTag::Byte(1));
            }
        } else if age.age_ticks != 0 || age.is_baby {
            let ticks = if age.is_baby && age.age_ticks >= 0 {
                -24_000
            } else {
                age.age_ticks
            };
            tag.insert("Age", NbtTag::Int(ticks));
        }
    }
    if let Some(strength) = entity.get::<&super::components::LlamaStrength>() {
        tag.insert("Strength", NbtTag::Int(i32::from(strength.0)));
    }
    if let Some(uuid) = entity
        .get::<&super::components::Leashable>()
        .and_then(|l| l.holder_uuid)
    {
        tag.insert("leash", NbtTag::IntArray(uuid_to_int_array(uuid)));
    }
    if let Some(h) = entity.get::<&super::components::EquineState>() {
        if h.chest {
            tag.insert("ChestedHorse", NbtTag::Byte(1));
        }
        if let Some(delay) = h.despawn_delay {
            tag.insert("DespawnDelay", NbtTag::Int(delay));
        }
        tag.insert("Tame", NbtTag::Byte(h.tamed as i8));
        tag.insert("Bred", NbtTag::Byte(h.bred as i8));
        tag.insert("Temper", NbtTag::Int(h.temper));
        if let Some(owner) = h.owner {
            tag.insert("Owner", NbtTag::IntArray(uuid_to_int_array(owner)));
        }
        if h.trap || h.trap_time > 0 {
            tag.insert("SkeletonTrap", NbtTag::Byte(h.trap as i8));
            tag.insert("SkeletonTrapTime", NbtTag::Int(h.trap_time));
        }
    }
    if let Some(saddle) = entity
        .get::<&super::components::NautilusState>()
        .and_then(|n| n.saddle.clone())
        .or_else(|| {
            entity
                .get::<&super::components::EquineState>()
                .and_then(|h| h.saddle.clone())
        })
        .or_else(|| {
            entity
                .get::<&super::components::CamelState>()
                .and_then(|c| c.saddle.clone())
        })
        .or_else(|| {
            entity
                .get::<&super::components::StriderState>()
                .and_then(|h| h.saddle.clone())
        })
    {
        let mut equipment = tag.get_compound("equipment").cloned().unwrap_or_default();
        equipment.insert("saddle", NbtTag::Compound(saddle.to_nbt()));
        tag.insert("equipment", NbtTag::Compound(equipment));
    }
    if let Some((p, radius)) = entity
        .get::<&super::components::FireballState>()
        .and_then(|s| s.home)
    {
        tag.insert("home_radius", NbtTag::Int(radius));
        tag.insert("home_pos", NbtTag::IntArray(vec![p.x, p.y, p.z]));
    }
    if let Some(t) = entity.get::<&super::aquatic::TurtleState>() {
        tag.insert(
            "home_pos",
            NbtTag::IntArray(vec![t.home.x, t.home.y, t.home.z]),
        );
        tag.insert("has_egg", NbtTag::Byte(i8::from(t.egg)));
    }
    if let Some(d) = entity.get::<&super::aquatic::DolphinState>() {
        tag.insert("GotFish", NbtTag::Byte(d.fed.into()));
        tag.insert("Moistness", NbtTag::Int(d.moisture));
    }
    if let Some(s) = entity.get::<&super::aquatic::SquidState>()
        && entity
            .get::<&MobCore>()
            .is_some_and(|m| m.mob_kind == MobKind::GlowSquid)
    {
        tag.insert("DarkTicksRemaining", NbtTag::Int(s.dark));
    }
    if let Some(b) = entity.get::<&super::components::BeeState>() {
        for (key, p) in [("hive_pos", b.hive), ("flower_pos", b.flower)] {
            if let Some(p) = p {
                tag.insert(key, NbtTag::IntArray(vec![p.x, p.y, p.z]));
            }
        }
        tag.insert("HasNectar", NbtTag::Byte(b.nectar as i8));
        tag.insert("HasStung", NbtTag::Byte(b.stung as i8));
        tag.insert("TicksSincePollination", NbtTag::Int(b.ticks));
        tag.insert("CannotEnterHiveTicks", NbtTag::Int(b.stay_out));
        tag.insert("CropsGrownSincePollination", NbtTag::Int(b.crops));
    }
    if let Some(fox) = entity.get::<&super::components::FoxState>() {
        tag.insert(
            "Type",
            NbtTag::String(if fox.snow { "snow" } else { "red" }.to_owned()),
        );
        tag.insert(
            "Trusted",
            NbtTag::List(
                fox.trusted
                    .iter()
                    .flatten()
                    .map(|id| NbtTag::IntArray(uuid_to_int_array(*id)))
                    .collect(),
            ),
        );
        for (key, mask) in [("Sleeping", 32), ("Sitting", 1), ("Crouching", 4)] {
            tag.insert(key, NbtTag::Byte(i8::from(fox.flags & mask != 0)));
        }
        if let Some(id) = fox.love_cause
            && tag.get_int("InLove").is_some()
        {
            tag.insert("LoveCause", NbtTag::IntArray(uuid_to_int_array(id)));
        }
    }
    if let Some(rabbit) = entity.get::<&super::components::RabbitState>() {
        tag.insert("RabbitType", NbtTag::Int(rabbit.variant));
        tag.insert("MoreCarrotTicks", NbtTag::Int(rabbit.more_carrot_ticks));
    }
    if let Some(panda) = entity.get::<&super::components::PandaState>() {
        tag.insert(
            "MainGene",
            NbtTag::String(super::components::panda_gene_name(panda.main_gene).to_owned()),
        );
        tag.insert(
            "HiddenGene",
            NbtTag::String(super::components::panda_gene_name(panda.hidden_gene).to_owned()),
        );
    }
    if let Some(bird) = entity.get::<&super::components::ParrotState>() {
        tag.insert("Variant", NbtTag::Int(bird.variant));
        if bird.silent {
            tag.insert("Silent", NbtTag::Byte(1));
        }
    }
    if let Some(tame) = entity.get::<&Tameable>() {
        if let Some(owner) = tame.owner_uuid {
            tag.insert("Owner", NbtTag::IntArray(uuid_to_int_array(owner)));
        }
        if tame.sitting {
            tag.insert("Sitting", NbtTag::Byte(1));
        }
    }
    if let Some(nav) = entity.get::<&MobNavigation>() {
        if !nav.path.is_empty() {
            let path: Vec<NbtTag> = nav
                .path
                .iter()
                .map(|p| NbtTag::IntArray(vec![p.x, p.y, p.z]))
                .collect();
            tag.insert("ZCraftPath", NbtTag::List(path));
            tag.insert("ZCraftPathIndex", NbtTag::Int(nav.path_index as i32));
        }
        tag.insert(
            "ZCraftRepathCooldown",
            NbtTag::Short(nav.repath_cooldown.min(i16::MAX as u16) as i16),
        );
    }
    if let Some(bogged) = entity.get::<&BoggedState>() {
        tag.insert("sheared", NbtTag::Byte(i8::from(bogged.sheared)));
    }
    if let Some(g) = entity.get::<&super::components::GoatState>() {
        let adult = !entity.get::<&Ageable>().is_some_and(|a| a.is_baby);
        for (name, flag) in [
            ("HasLeftHorn", adult && g.horns[0]),
            ("HasRightHorn", adult && g.horns[1]),
            ("IsScreamingGoat", g.screaming),
        ] {
            tag.insert(name, NbtTag::Byte(flag as i8));
        }
    }
    if let Some(t) = entity.get::<&ArmadilloTimers>() {
        tag.insert("scute_time", NbtTag::Int(t.scute));
    }
    if let Some(state) = entity.get::<&ArmadilloState>() {
        let name = match *state {
            ArmadilloState::Idle => "idle",
            ArmadilloState::Rolling => "rolling",
            ArmadilloState::Scared => "scared",
            ArmadilloState::Unrolling => "unrolling",
        };
        tag.insert("state", NbtTag::String(name.to_owned()));
    }
    if let Some(cat) = entity.get::<&super::components::FelineState>() {
        if let Some(name) = cat.custom_name.as_deref() {
            tag.insert("CustomName", name.clone());
        }
        if entity.get::<&super::components::CatState>().is_none() {
            tag.insert("Trusting", NbtTag::Byte(i8::from(cat.trusting)));
        }
    }
    if let Some(bat) = entity.get::<&BatState>() {
        tag.insert("BatFlags", NbtTag::Byte(bat.flags as i8));
        if bat.silent {
            tag.insert("Silent", NbtTag::Byte(1));
        }
    }
    if let Some(mite) = entity.get::<&EndermiteState>() {
        tag.insert("Lifetime", NbtTag::Int(mite.lifetime));
    }
    if let Some(phantom) = entity.get::<&PhantomState>() {
        if let Some(anchor) = phantom.anchor {
            tag.insert(
                "anchor_pos",
                NbtTag::IntArray(vec![anchor.x, anchor.y, anchor.z]),
            );
        }
        tag.insert("size", NbtTag::Int(i32::from(phantom.size)));
        tag.insert(
            "Paper.ShouldBurnInDay",
            NbtTag::Byte(i8::from(phantom.should_burn_in_day)),
        );
    }
    if let Some(size) = entity.get::<&CubeSize>() {
        tag.insert("Size", NbtTag::Int(i32::from(size.0) - 1));
    }
    if let Some(state) = entity.get::<&CubeMobState>() {
        tag.insert("wasOnGround", NbtTag::Byte(i8::from(state.was_on_ground)));
        tag.insert("Paper.canWander", NbtTag::Byte(i8::from(state.can_wander)));
    }
    if let Some(sulfur) = entity.get::<&SulfurCubeState>() {
        if !sulfur.body_item.is_empty() {
            let mut equipment = tag.get_compound("equipment").cloned().unwrap_or_default();
            equipment.insert("body", NbtTag::Compound(sulfur.body_item.to_nbt()));
            tag.insert("equipment", NbtTag::Compound(equipment));
        }
        tag.insert("pickup_timer", NbtTag::Int(sulfur.pickup_timer));
        tag.insert("from_bucket", NbtTag::Byte(i8::from(sulfur.from_bucket)));
        tag.insert("fuse", NbtTag::Int(sulfur.fuse));
    }
    if let Some(dragon) = entity.get::<&super::DragonState>() {
        tag.insert("DragonPhase", NbtTag::Int(dragon.phase as i32));
    }
    if let Some(core) = entity.get::<&MobCore>() {
        if let Some(fish) = entity.get::<&super::aquatic::AquaticMob>() {
            fish.save(core.mob_kind, &mut tag);
        }
        tag.insert(
            "ZCraftAttackCooldown",
            NbtTag::Short(core.attack_cooldown.min(i16::MAX as u16) as i16),
        );
        if core.no_ai {
            tag.insert("NoAI", NbtTag::Byte(1));
        }
        tag.insert("Bukkit.Aware", NbtTag::Byte(i8::from(core.aware)));
        if core.persistence_required {
            tag.insert("PersistenceRequired", NbtTag::Byte(1));
        }
        let base = core.mob_kind.follow_range();
        if core.follow_range != base {
            let mut modifier = NbtCompound::new();
            modifier.insert(
                "id",
                NbtTag::String(MobCore::RANDOM_SPAWN_BONUS_ID.to_owned()),
            );
            modifier.insert("amount", NbtTag::Double(core.follow_range / base - 1.0));
            modifier.insert(
                "operation",
                NbtTag::String("add_multiplied_base".to_owned()),
            );
            let mut attribute = NbtCompound::new();
            attribute.insert(
                "id",
                NbtTag::String(MobCore::FOLLOW_RANGE_ATTRIBUTE_ID.to_owned()),
            );
            attribute.insert("base", NbtTag::Double(base));
            attribute.insert("modifiers", NbtTag::List(vec![NbtTag::Compound(modifier)]));
            tag.insert(
                "attributes",
                NbtTag::List(vec![NbtTag::Compound(attribute)]),
            );
        }
    }
    if let Some(combat) = entity.get::<&MobCombatTarget>() {
        if let Some(uuid) = combat.target_uuid {
            tag.insert("ZCraftTarget", NbtTag::IntArray(uuid_to_int_array(uuid)));
        }
        if entity
            .get::<&MobCore>()
            .is_some_and(|core| core.mob_kind.uses_persistent_anger())
        {
            let end = if combat.anger_end_time == 0 {
                -1
            } else {
                combat.anger_end_time as i64
            };
            tag.insert("anger_end_time", NbtTag::Long(end));
            if let Some(uuid) = combat.angry_at {
                tag.insert("angry_at", NbtTag::IntArray(uuid_to_int_array(uuid)));
            }
        }
    }
    if let Some(brain) = entity.get::<&super::MobBrain>() {
        tag.insert("Brain", NbtTag::Compound(brain.to_nbt()));
    }
    tag
}

/// Restores a persisted entity into `out` from vanilla-style entity NBT at `game_time = 0`,
/// returning the entity's persistent [`Uuid`] on success or `None` for unknown/player types.
pub fn entity_from_nbt(
    id: EntityId,
    dimension: &str,
    tag: &NbtCompound,
    out: &mut hecs::EntityBuilder,
) -> Option<Uuid> {
    entity_from_nbt_at(id, dimension, tag, 0, out)
}

/// Restores a persisted entity into `out` from vanilla-style entity NBT using `game_time`
/// to convert legacy relative `AngerTime` ticks into an absolute `anger_end_time` deadline
/// (`NeutralMob.readPersistentAngerSaveData`).
pub fn entity_from_nbt_at(
    id: EntityId,
    dimension: &str,
    tag: &NbtCompound,
    game_time: u64,
    out: &mut hecs::EntityBuilder,
) -> Option<Uuid> {
    let type_name = tag.get_string("id")?;
    let pos = tag
        .get_list("Pos")
        .filter(|l| l.len() == 3)
        .map(|l| Vec3::new(nbt_double(&l[0]), nbt_double(&l[1]), nbt_double(&l[2])))?;
    let (yaw, pitch) = tag
        .get_list("Rotation")
        .filter(|l| l.len() == 2)
        .map(|l| (nbt_float(&l[0]), nbt_float(&l[1])))
        .unwrap_or((0.0, 0.0));
    let velocity = tag
        .get_list("Motion")
        .filter(|l| l.len() == 3)
        .map(|l| Vec3::new(nbt_double(&l[0]), nbt_double(&l[1]), nbt_double(&l[2])))
        .unwrap_or(Vec3::ZERO);
    let uuid = match tag.get("UUID") {
        Some(NbtTag::IntArray(values)) => uuid_from_int_array(values).unwrap_or_else(Uuid::new_v4),
        _ => Uuid::new_v4(),
    };

    out.clear();

    if type_name == "minecraft:item" {
        let stack = ItemStack::from_nbt(tag.get_compound("Item")?)?;
        let pickup_delay = tag.get_short("PickupDelay").unwrap_or(0).max(0) as u16;
        let age_ticks = u32::from(tag.get_short("Age").unwrap_or(0).max(0) as u16);
        let mut bundle = ItemBundle::new(id, uuid, dimension.to_owned(), stack, pos, pickup_delay);
        bundle.transform.yaw = yaw;
        bundle.transform.pitch = pitch;
        bundle.transform.on_ground = true;
        bundle.velocity = Velocity(velocity);
        bundle.item.age_ticks = age_ticks;
        out.add_bundle(bundle);
        return Some(uuid);
    }

    let mob_kind = MobKind::from_saved_name(type_name)?;
    build_mob_entity(out, id, uuid, dimension.to_owned(), mob_kind, pos);

    if let Some(bogged) = out.get_mut::<&mut BoggedState>() {
        bogged.sheared = tag.get_byte("sheared").unwrap_or(0) != 0;
    }
    if let Some(g) = out.get_mut::<&mut super::components::GoatState>() {
        g.screaming = tag.get_byte("IsScreamingGoat").unwrap_or_default() != 0;
        g.horns = ["HasLeftHorn", "HasRightHorn"].map(|k| {
            tag.get_int("Age").unwrap_or_default() < 0 || tag.get_byte(k).unwrap_or(1) != 0
        });
    }
    if let Some(c) = out.get_mut::<&mut super::components::CopperState>() {
        c.next_weather = tag.get_long("next_weather_age").unwrap_or(-1);
        c.weather = super::components::CopperState::WEATHER
            .iter()
            .position(|s| Some(*s) == tag.get_string("weather_state"))
            .unwrap_or_default() as u8;
    }
    if let Some(c) = out.get_mut::<&mut super::components::CamelState>() {
        let explicit = tag.get_long("LastPoseTick");
        c.last_pose_tick = explicit.unwrap_or(0);
        c.initial_stand = explicit.is_none();
        c.saddle = tag
            .get_compound("equipment")
            .and_then(|e| e.get_compound("saddle"))
            .filter(|v| v.get_string("id") == Some("minecraft:saddle"))
            .and_then(ItemStack::from_nbt)
            .filter(|i| !i.is_empty());
    }
    if let Some(g) = out.get_mut::<&mut super::components::HappyGhastState>() {
        g.still_timeout = tag.get_int("still_timeout").unwrap_or(0).max(0);
        g.synced_still = g.still_timeout > 0;
        g.harness = tag
            .get_compound("equipment")
            .and_then(|e| e.get_compound("body"))
            .and_then(ItemStack::from_nbt)
            .filter(|i| {
                !i.is_empty()
                    && crate::core::GameRegistries::global()
                        .items
                        .get_key_by_id(i.item_id)
                        .is_some_and(|n| {
                            crate::core::TagRegistry::global()
                                .has_item_tag("minecraft:harnesses", &n.to_string())
                        })
            });
    }
    if mob_kind == super::ai::HAPPY_GHAST {
        let is_baby = out.get::<&super::Ageable>().is_some_and(|a| a.is_baby);
        if let Some(g) = out.get_mut::<&mut super::components::HappyGhastState>() {
            g.was_baby = is_baby;
            if is_baby {
                g.still_timeout = 0;
                g.synced_still = false;
            }
        }
        if is_baby && let Some(nav) = out.get_mut::<&mut super::MobNavigation>() {
            nav.removed_goal_slots = u32::MAX;
        }
    }
    if mob_kind == super::ai::CAMEL_HUSK
        && let Some(age) = out.get_mut::<&mut super::Ageable>()
    {
        if age.age_ticks < 0 {
            age.age_ticks = 0;
        }
        age.is_baby = false;
        age.love_ticks = 0;
    }
    if mob_kind.is_camel()
        && let Some(sitting) = out
            .get::<&super::components::CamelState>()
            .map(|c| c.is_sitting())
        && sitting
    {
        let baby = out.get::<&super::Ageable>().is_some_and(|a| a.is_baby);
        if let Some(col) = out.get_mut::<&mut super::Collider>() {
            let (hw, h) = if baby { (0.475, 0.425) } else { (0.85, 0.945) };
            *col = super::Collider::new(hw, h);
        }
    }
    if let Some(p) = out.get_mut::<&mut super::components::PiglinState>() {
        p.immune_to_zombification = tag.get_byte("IsImmuneToZombification") == Some(1);
        p.synced_immune = p.immune_to_zombification;
        p.time_in_overworld = tag.get_int("TimeInOverworld").unwrap_or(0).max(0);
        p.cannot_hunt = tag.get_byte("CannotHunt") == Some(1);
        p.inventory.clear();
        if let Some(items) = tag.get_list("Inventory") {
            for entry in items.iter().take(8) {
                if let NbtTag::Compound(c) = entry
                    && let Some(stack) = ItemStack::from_nbt(c)
                    && !stack.is_empty()
                {
                    p.inventory.push(stack);
                }
            }
        }
    }
    if let Some(h) = out.get_mut::<&mut super::components::HoglinState>() {
        h.immune_to_zombification = tag.get_byte("IsImmuneToZombification") == Some(1);
        h.synced_immune = h.immune_to_zombification;
        h.time_in_overworld = tag.get_int("TimeInOverworld").unwrap_or(0).max(0);
        h.cannot_be_hunted = tag.get_byte("CannotBeHunted") == Some(1);
    }
    if let Some(a) = out.get_mut::<&mut super::components::AllayState>() {
        a.cooldown = tag.get_long("DuplicationCooldown").unwrap_or(0).max(0);
        if let Some(NbtTag::Compound(item)) = tag.get_list("Inventory").and_then(|l| l.first())
            && let Some(stack) = ItemStack::from_nbt(item)
        {
            a.cargo = stack;
        }
    }
    if let Some(t) = out.get_mut::<&mut ArmadilloTimers>() {
        t.scute = tag.get_int("scute_time").unwrap_or(t.scute);
    }
    if let Some(state) = out.get_mut::<&mut ArmadilloState>() {
        *state = match tag.get_string("state") {
            Some("rolling") => ArmadilloState::Rolling,
            Some("scared") => ArmadilloState::Scared,
            Some("unrolling") => ArmadilloState::Unrolling,
            _ => ArmadilloState::Idle,
        };
    }
    if let Some(cat) = out.get_mut::<&mut super::components::FelineState>() {
        cat.custom_name = tag.get("CustomName").cloned().map(Box::new);
        cat.trusting =
            mob_kind == super::ai::OCELOT && tag.get_byte("Trusting").unwrap_or_default() != 0;
    }
    if let Some(bat) = out.get_mut::<&mut BatState>() {
        bat.flags = tag.get_byte("BatFlags").unwrap_or_default() as u8;
        bat.silent = tag.get_byte("Silent").unwrap_or_default() != 0;
    }
    if let Some(mite) = out.get_mut::<&mut EndermiteState>() {
        mite.lifetime = tag.get_int("Lifetime").unwrap_or_default();
    }
    if let Some(phantom) = out.get_mut::<&mut PhantomState>() {
        phantom.anchor = match tag.get("anchor_pos") {
            Some(NbtTag::IntArray(v)) if v.len() == 3 => Some(BlockPos::new(v[0], v[1], v[2])),
            _ => None,
        };
        phantom.size = tag.get_int("size").unwrap_or(0).clamp(0, 64) as u8;
        phantom.should_burn_in_day = tag.get_byte("Paper.ShouldBurnInDay").unwrap_or(1) != 0;
        let scale = 1.0 + 0.15 * f32::from(phantom.size);
        if let Some(col) = out.get_mut::<&mut Collider>() {
            col.half_width *= f64::from(scale);
            col.height *= f64::from(scale);
        }
    }
    if let Some(size) = out.get_mut::<&mut CubeSize>() {
        size.0 = (tag.get_int("Size").unwrap_or_default().clamp(0, 126) + 1) as u8;
    }
    if let Some(size) = out.get::<&CubeSize>().map(|s| s.0)
        && out.get::<&CubeSize>().is_some()
    {
        let scale = f64::from(size);
        if let Some(col) = out.get_mut::<&mut Collider>() {
            col.half_width *= scale;
            col.height *= scale;
        }
        if let Some(living) = out.get_mut::<&mut LivingStats>() {
            living.max_health = mob_kind.cube_max_health(size);
            living.health = living.max_health;
        }
    }
    if let Some(state) = out.get_mut::<&mut CubeMobState>() {
        state.was_on_ground = tag.get_byte("wasOnGround").unwrap_or(0) != 0;
        state.can_wander = tag.get_byte("Paper.canWander") != Some(0);
    }
    if let Some(sulfur) = out.get_mut::<&mut SulfurCubeState>() {
        sulfur.pickup_timer = tag.get_int("pickup_timer").unwrap_or_default();
        sulfur.from_bucket = tag.get_byte("from_bucket").unwrap_or(0) != 0;
        let fuse = tag.get_int("fuse").unwrap_or(-1);
        sulfur.fuse = fuse;
        sulfur.max_fuse = fuse;
        if let Some(body) = tag
            .get_compound("equipment")
            .and_then(|e| e.get_compound("body"))
            .and_then(ItemStack::from_nbt)
        {
            sulfur.body_item = body;
        }
        sulfur.refresh_archetype();
    }
    if let Some(nav) = out.get_mut::<&mut MobNavigation>() {
        let has_body = out_has_sulfur_body_hint(tag);
        if has_body {
            let count = crate::entity::ai::goals_for_mob(mob_kind).len().min(32);
            nav.removed_goal_slots = if count == 32 {
                u32::MAX
            } else {
                (1u32 << count) - 1
            };
        }
    }
    if let Some(tf) = out.get_mut::<&mut Transform>() {
        tf.yaw = yaw;
        tf.pitch = pitch;
        tf.on_ground = if mob_kind == super::ai::PARROT {
            tag.get_byte("OnGround") == Some(1)
        } else {
            true
        };
    }
    if let Some(controls) = out.get_mut::<&mut super::MobControls>() {
        controls.head_yaw = yaw;
        controls.body_yaw = yaw;
        controls.body_control.last_stable_head_yaw = yaw;
    }
    if let Some(vel) = out.get_mut::<&mut Velocity>() {
        vel.0 = velocity;
    }
    if let Some(max) = mob_kind.aquatic_air()
        && let Some(air) = tag.get_short("Air")
        && let Some(living) = out.get_mut::<&mut LivingStats>()
    {
        living.air_supply = i32::from(air).clamp(-19, max);
    }
    if let Some(strength) = out.get_mut::<&mut super::components::LlamaStrength>() {
        strength.0 = tag.get_int("Strength").unwrap_or(1).clamp(1, 5) as u8;
    }
    if mob_kind == MobKind::Wolf
        && let Some(NbtTag::IntArray(values)) = tag.get("Owner")
        && uuid_from_int_array(values).is_some()
        && let Some(living) = out.get_mut::<&mut LivingStats>()
    {
        living.max_health = 40.;
        living.health = 40.;
    }
    if let Some(NbtTag::Float(h)) = tag.get("Health")
        && let Some(living) = out.get_mut::<&mut LivingStats>()
    {
        living.health = h.max(0.0).min(living.max_health);
    }
    if let Some(creeper) = out.get_mut::<&mut CreeperState>() {
        creeper.ignited = tag.get_byte("ignited").unwrap_or_default() != 0;
        creeper.max_fuse = tag.get_short("Fuse").unwrap_or(30).max(0) as u16;
        creeper.explosion_radius = tag.get_byte("ExplosionRadius").unwrap_or(3).max(0) as u8;
        creeper.powered = tag.get_byte("powered").unwrap_or(0) != 0;
    }
    if let Some(head) = tag
        .get_compound("equipment")
        .and_then(|e| e.get_compound("head"))
        .or_else(|| match tag.get_list("ArmorItems")?.get(3)? {
            NbtTag::Compound(c) => Some(c),
            _ => None,
        })
        .and_then(ItemStack::from_nbt)
        .filter(|s| !s.is_empty())
    {
        out.add(HeadEquipment(head));
    }
    if let Some(NbtTag::List(hands)) = tag.get("HandItems") {
        let main_hand = hands
            .first()
            .and_then(|t| match t {
                NbtTag::Compound(c) => ItemStack::from_nbt(c),
                _ => None,
            })
            .unwrap_or_default();
        let off_hand = hands
            .get(1)
            .and_then(|t| match t {
                NbtTag::Compound(c) => ItemStack::from_nbt(c),
                _ => None,
            })
            .unwrap_or_default();
        if let Some(hand) = out.get_mut::<&mut HandEquipment>() {
            hand.main_hand = main_hand;
            hand.off_hand = off_hand;
        } else if !main_hand.is_empty() || !off_hand.is_empty() {
            out.add(HandEquipment {
                main_hand,
                off_hand,
            });
        }
    }
    if let Some(sheep) = out.get_mut::<&mut SheepState>()
        && let Some(sheared) = tag.get_byte("Sheared")
    {
        sheep.sheared = sheared != 0;
    }
    if let Some(dragon) = out.get_mut::<&mut super::DragonState>()
        && let Some(phase_id) = tag.get_int("DragonPhase")
    {
        dragon.phase = super::DragonPhase::from_id(phase_id);
    }
    let mut is_baby = false;
    if let Some(age) = out.get_mut::<&mut Ageable>() {
        let ticks = tag.get_int("Age");
        let flag = tag.get_byte("IsBaby").map(|b| b != 0);
        // Older ZCraft worlds wrote IsBaby for all species. Prefer the native field.
        age.age_locked = tag.get_byte("AgeLocked").unwrap_or(0) != 0;
        age.is_baby = if mob_kind.uses_zombie_baby_nbt() {
            flag.or_else(|| ticks.map(|a| a < 0)).unwrap_or(false)
        } else {
            age.age_ticks = ticks.unwrap_or_default();
            ticks.map(|a| a < 0).or(flag).unwrap_or(false)
        };
        if !age.is_baby && age.age_ticks == 0 {
            age.love_ticks = tag
                .get_int("InLove")
                .unwrap_or_default()
                .clamp(0, i32::from(u16::MAX)) as u16;
        }
        is_baby = age.is_baby;
    }
    if is_baby && let Some(collider) = out.get_mut::<&mut Collider>() {
        *collider = Collider::for_mob(mob_kind, true);
    }
    if let Some(brain) = out.get_mut::<&mut super::MobBrain>() {
        if is_baby && let Some(baby_brain) = super::MobBrain::for_species(mob_kind, true, None) {
            *brain = baby_brain;
        }
        if let Some(brain_tag) = tag.get_compound("Brain") {
            brain.load_nbt(brain_tag);
        }
    }
    if super::aquatic::AquaticMob::supports(mob_kind) {
        super::aquatic::AquaticMob::load(out, mob_kind, tag);
    }
    if let Some(tame) = out.get_mut::<&mut Tameable>() {
        if let Some(NbtTag::IntArray(values)) = tag.get("Owner") {
            tame.owner_uuid = uuid_from_int_array(values);
        }
        if let Some(sitting) = tag.get_byte("Sitting") {
            tame.sitting = sitting != 0;
        }
        let flags = if tame.owner_uuid.is_some() {
            4 | u8::from(tame.sitting)
        } else {
            0
        };
        if mob_kind == MobKind::Wolf {
            tame.wolf_pose.0 = flags;
        }
        if let Some(bird) = out.get_mut::<&mut super::components::ParrotState>() {
            bird.variant = tag.get_int("Variant").unwrap_or(0).clamp(0, 4);
            bird.silent = tag.get_byte("Silent").unwrap_or_default() != 0;
            bird.flags = flags;
        }
        if let Some(cat) = out.get_mut::<&mut super::components::CatState>() {
            cat.flags = flags;
        }
    }
    if let Some(l) = out.get_mut::<&mut super::components::Leashable>()
        && let Some(NbtTag::IntArray(values)) = tag.get("leash")
    {
        l.holder_uuid = uuid_from_int_array(values);
    }
    if let Some(h) = out.get_mut::<&mut super::components::EquineState>() {
        h.chest = tag.get_byte("ChestedHorse") == Some(1);
        if h.despawn_delay.is_some() {
            h.despawn_delay = Some(tag.get_int("DespawnDelay").unwrap_or(47999));
        }
        h.tamed = tag.get_byte("Tame") == Some(1);
        h.bred = tag.get_byte("Bred") == Some(1);
        h.temper = tag.get_int("Temper").unwrap_or_default();
        if let Some(NbtTag::IntArray(values)) = tag.get("Owner") {
            h.owner = uuid_from_int_array(values);
        }
        h.trap = tag.get_byte("SkeletonTrap") == Some(1);
        h.trap_time = tag.get_int("SkeletonTrapTime").unwrap_or_default();
        h.saddle = tag
            .get_compound("equipment")
            .and_then(|e| e.get_compound("saddle"))
            .filter(|v| v.get_string("id") == Some("minecraft:saddle"))
            .and_then(ItemStack::from_nbt)
            .filter(|i| !i.is_empty());
    }
    if let Some(s) = out.get_mut::<&mut super::components::NautilusState>() {
        s.saddle = tag
            .get_compound("equipment")
            .and_then(|e| e.get_compound("saddle"))
            .filter(|v| v.get_string("id") == Some("minecraft:saddle"))
            .and_then(ItemStack::from_nbt)
            .filter(|i| !i.is_empty());
    }
    if let Some(s) = out.get_mut::<&mut super::components::StriderState>() {
        s.saddle = tag
            .get_compound("equipment")
            .and_then(|e| e.get_compound("saddle"))
            .filter(|v| v.get_string("id") == Some("minecraft:saddle"))
            .and_then(ItemStack::from_nbt)
            .filter(|i| !i.is_empty());
    }
    if let Some(f) = out.get_mut::<&mut super::components::FireballState>()
        && let Some(radius) = tag.get_int("home_radius").filter(|r| *r >= 0)
    {
        let home = match tag.get("home_pos") {
            Some(NbtTag::IntArray(v)) if v.len() == 3 => BlockPos::new(v[0], v[1], v[2]),
            _ => BlockPos::new(0, 0, 0),
        };
        f.home = Some((home, radius));
    }
    if let Some(t) = out.get_mut::<&mut super::aquatic::TurtleState>() {
        t.egg = tag.get_byte("has_egg") == Some(1);
        if let Some(NbtTag::IntArray(v)) = tag.get("home_pos")
            && v.len() == 3
        {
            t.home = BlockPos::new(v[0], v[1], v[2]);
        }
    }
    if let Some(d) = out.get_mut::<&mut super::aquatic::DolphinState>() {
        d.moisture = tag.get_int("Moistness").unwrap_or(2400);
        d.fed = tag.get_byte("GotFish") == Some(1);
    }
    if mob_kind == MobKind::GlowSquid
        && let Some(s) = out.get_mut::<&mut super::aquatic::SquidState>()
    {
        s.dark = tag.get_int("DarkTicksRemaining").unwrap_or_default().max(0);
    }
    if let Some(b) = out.get_mut::<&mut super::components::BeeState>() {
        let pos = |key: &str| match tag.get(key) {
            Some(NbtTag::IntArray(v)) if v.len() == 3 => {
                Some(crate::core::BlockPos::new(v[0], v[1], v[2]))
            }
            _ => None,
        };
        b.hive = pos("hive_pos");
        b.flower = pos("flower_pos");
        b.nectar = tag.get_byte("HasNectar") == Some(1);
        b.stung = tag.get_byte("HasStung") == Some(1);
        b.ticks = tag.get_int("TicksSincePollination").unwrap_or(0);
        b.stay_out = tag.get_int("CannotEnterHiveTicks").unwrap_or(0);
        b.crops = tag.get_int("CropsGrownSincePollination").unwrap_or(0);
    }
    if let Some(fox) = out.get_mut::<&mut super::components::FoxState>() {
        fox.snow = tag.get_string("Type") == Some("snow");
        if let Some(NbtTag::List(list)) = tag.get("Trusted") {
            for entry in list {
                if let NbtTag::IntArray(values) = entry
                    && let Some(id) = uuid_from_int_array(values)
                {
                    fox.trust(id);
                }
            }
        }
        for (key, mask) in [("Sleeping", 32), ("Sitting", 1), ("Crouching", 4)] {
            if tag.get_byte(key).unwrap_or(0) != 0 {
                fox.flags |= mask;
            }
        }
        fox.last_flags = fox.flags;
        if let Some(NbtTag::IntArray(values)) = tag.get("LoveCause") {
            fox.love_cause = uuid_from_int_array(values);
        }
    }
    if let Some(rabbit) = out.get_mut::<&mut super::components::RabbitState>() {
        rabbit.variant = match tag.get_int("RabbitType").unwrap_or(0) {
            id @ (0 | 1 | 2 | 3 | 4 | 5 | 99) => id,
            _ => 0,
        };
        rabbit.more_carrot_ticks = tag.get_int("MoreCarrotTicks").unwrap_or(0).max(0);
    }
    if let Some(panda) = out.get_mut::<&mut super::components::PandaState>() {
        panda.main_gene = tag
            .get_string("MainGene")
            .and_then(super::components::panda_gene_id)
            .unwrap_or(0);
        panda.hidden_gene = tag
            .get_string("HiddenGene")
            .and_then(super::components::panda_gene_id)
            .unwrap_or(0);
    }
    if let Some(nav) = out.get_mut::<&mut MobNavigation>() {
        if let Some(NbtTag::List(path)) = tag.get("ZCraftPath") {
            nav.path = path
                .iter()
                .filter_map(|entry| match entry {
                    NbtTag::IntArray(v) if v.len() == 3 => Some(BlockPos::new(v[0], v[1], v[2])),
                    _ => None,
                })
                .collect();
            nav.path_index = tag.get_int("ZCraftPathIndex").unwrap_or(0).max(0) as usize;
        }
        nav.repath_cooldown = tag.get_short("ZCraftRepathCooldown").unwrap_or(0).max(0) as u16;
    }
    if let Some(z) = out.get_mut::<&mut super::components::ZombieGoals>() {
        z.in_water_time = tag
            .get_int("InWaterTime")
            .unwrap_or_default()
            .clamp(-1, 600);
        z.conversion = tag.get_int("DrownedConversionTime").filter(|t| *t >= 0);
        z.can_break_doors = tag.get_byte("CanBreakDoors").unwrap_or(0) != 0;
    }
    if let Some(v) = out.get_mut::<&mut super::components::VillagerState>() {
        if let Some(NbtTag::Compound(vd)) = tag.get("VillagerData") {
            if let Some(t) = vd.get_string("type") {
                v.villager_type = villager_type_id(t);
            }
            if let Some(p) = vd.get_string("profession") {
                v.profession = villager_profession_id(p);
            }
            if let Some(level) = vd.get_int("level") {
                v.level = level.max(1);
            }
        }
        if let Some(xp) = tag.get_int("Xp") {
            v.xp = xp.max(0);
        }
    }
    if let Some(cure) = out.get_mut::<&mut super::components::ZombieVillagerCuring>() {
        let t = tag.get_int("ConversionTime").unwrap_or(-1);
        cure.conversion_time = if t >= 0 { t } else { -1 };
        cure.conversion_starter = match tag.get("ConversionPlayer") {
            Some(NbtTag::IntArray(vals)) => uuid_from_int_array(vals),
            _ => None,
        };
    }
    if let Some(em) = out.get_mut::<&mut super::components::EndermanState>()
        && let Some(NbtTag::Compound(carried)) = tag.get("carriedBlockState")
        && let Some(name) = carried.get_string("Name")
    {
        em.carried_block = GameRegistries::global()
            .block_state_id(name)
            .filter(|&id| id != 0);
    }
    if let Some(core) = out.get_mut::<&mut MobCore>() {
        core.no_ai = tag.get_byte("NoAI").unwrap_or(0) != 0;
        core.aware = tag.get_byte("Bukkit.Aware").unwrap_or(1) != 0;
        core.attack_cooldown = tag.get_short("ZCraftAttackCooldown").unwrap_or(0).max(0) as u16;
        if let Some(persist) = tag.get_byte("PersistenceRequired") {
            core.persistence_required = persist != 0;
        }
        if let Some(attributes) = tag.get_list("attributes") {
            for attribute in attributes {
                let NbtTag::Compound(attribute) = attribute else {
                    continue;
                };
                if attribute.get_string("id") != Some(MobCore::FOLLOW_RANGE_ATTRIBUTE_ID) {
                    continue;
                }
                let mut base = attribute.get_double("base").unwrap_or(0.0);
                let modifiers: Vec<&NbtCompound> = attribute
                    .get_list("modifiers")
                    .unwrap_or(&[])
                    .iter()
                    .filter_map(|modifier| match modifier {
                        NbtTag::Compound(modifier) => Some(modifier),
                        _ => None,
                    })
                    .collect();
                for modifier in &modifiers {
                    if modifier.get_string("operation") == Some("add_value") {
                        base += modifier.get_double("amount").unwrap_or(0.0);
                    }
                }
                let mut value = base;
                for modifier in &modifiers {
                    if modifier.get_string("operation") == Some("add_multiplied_base") {
                        value += base * modifier.get_double("amount").unwrap_or(0.0);
                    }
                }
                for modifier in &modifiers {
                    if modifier.get_string("operation") == Some("add_multiplied_total") {
                        value *= 1.0 + modifier.get_double("amount").unwrap_or(0.0);
                    }
                }
                core.follow_range = value;
                break;
            }
        }
    }
    if let Some(combat) = out.get_mut::<&mut MobCombatTarget>() {
        if let Some(NbtTag::IntArray(values)) = tag.get("ZCraftTarget") {
            combat.target_uuid = uuid_from_int_array(values);
        }
        if mob_kind.uses_persistent_anger() {
            // NeutralMob.readPersistentAngerSaveData: prefer absolute `anger_end_time`,
            // falling back to legacy relative `AngerTime` (Int ticks from `game_time`).
            combat.anger_end_time = if let Some(end_time) = tag.get_long("anger_end_time") {
                end_time.max(0) as u64
            } else if let Some(anger_time) = tag.get_int("AngerTime") {
                if anger_time > 0 {
                    game_time.saturating_add(anger_time as u64)
                } else {
                    0
                }
            } else {
                0
            };
            if let Some(NbtTag::IntArray(values)) =
                tag.get("angry_at").or_else(|| tag.get("AngryAt"))
            {
                combat.angry_at = uuid_from_int_array(values);
            }
        }
    }

    Some(uuid)
}

/// Vanilla `UUIDUtil.uuidToIntArray` layout.
pub(crate) fn uuid_to_int_array(uuid: Uuid) -> Vec<i32> {
    let (hi, lo) = uuid.as_u64_pair();
    vec![(hi >> 32) as i32, hi as i32, (lo >> 32) as i32, lo as i32]
}

pub(crate) fn uuid_from_int_array(values: &[i32]) -> Option<Uuid> {
    if values.len() != 4 {
        return None;
    }
    let hi = ((values[0] as u32 as u64) << 32) | (values[1] as u32 as u64);
    let lo = ((values[2] as u32 as u64) << 32) | (values[3] as u32 as u64);
    Some(Uuid::from_u64_pair(hi, lo))
}

const VILLAGER_TYPES: [&str; 7] = [
    "minecraft:desert",
    "minecraft:jungle",
    "minecraft:plains",
    "minecraft:savanna",
    "minecraft:snow",
    "minecraft:swamp",
    "minecraft:taiga",
];

const VILLAGER_PROFESSIONS: [&str; 15] = [
    "minecraft:none",
    "minecraft:armorer",
    "minecraft:butcher",
    "minecraft:cartographer",
    "minecraft:cleric",
    "minecraft:farmer",
    "minecraft:fisherman",
    "minecraft:fletcher",
    "minecraft:leatherworker",
    "minecraft:librarian",
    "minecraft:mason",
    "minecraft:nitwit",
    "minecraft:shepherd",
    "minecraft:toolsmith",
    "minecraft:weaponsmith",
];

fn villager_type_name(id: i32) -> &'static str {
    VILLAGER_TYPES
        .get(usize::try_from(id).unwrap_or(2))
        .copied()
        .unwrap_or("minecraft:plains")
}

fn villager_type_id(name: &str) -> i32 {
    VILLAGER_TYPES
        .iter()
        .position(|&entry| entry == name || entry.strip_prefix("minecraft:") == Some(name))
        .map(|i| i as i32)
        .unwrap_or(2)
}

fn villager_profession_name(id: i32) -> &'static str {
    VILLAGER_PROFESSIONS
        .get(usize::try_from(id).unwrap_or(0))
        .copied()
        .unwrap_or("minecraft:none")
}

fn villager_profession_id(name: &str) -> i32 {
    VILLAGER_PROFESSIONS
        .iter()
        .position(|&entry| entry == name || entry.strip_prefix("minecraft:") == Some(name))
        .map(|i| i as i32)
        .unwrap_or(0)
}

fn nbt_double(tag: &NbtTag) -> f64 {
    match tag {
        NbtTag::Double(v) => *v,
        NbtTag::Float(v) => f64::from(*v),
        _ => 0.0,
    }
}

fn out_has_sulfur_body_hint(tag: &NbtCompound) -> bool {
    tag.get_compound("equipment")
        .and_then(|e| e.get_compound("body"))
        .and_then(ItemStack::from_nbt)
        .is_some_and(|s| !s.is_empty())
}

fn nbt_float(tag: &NbtTag) -> f32 {
    match tag {
        NbtTag::Float(v) => *v,
        NbtTag::Double(v) => *v as f32,
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::EntityStore;
    use crate::world::DIM_OVERWORLD;

    #[test]
    fn aquatic_nbt_restores_name_variant_and_collision_size() {
        use crate::entity::aquatic::AquaticMob;
        let kind = MobKind::from_water_bucket("minecraft:salmon_bucket").unwrap();
        let mut store = EntityStore::new();
        let uuid = Uuid::new_v4();
        let mut stack = ItemStack::from_name("minecraft:salmon_bucket", 1).unwrap();
        stack.components_mut().custom_name = Some("Fin".into());
        assert!(
            stack
                .components_mut()
                .aquatic_variants
                .set("minecraft:salmon/size", 2)
        );
        store.with_spawn_builder(1, uuid, |b| {
            build_mob_entity(b, 1, uuid, DIM_OVERWORLD.into(), kind, Vec3::ZERO);
            AquaticMob::release(b, kind, &stack);
        });
        let tag = entity_to_nbt(store.entity_ref(1).unwrap());
        assert_eq!(tag.get_string("type"), Some("large"));
        let mut builder = hecs::EntityBuilder::new();
        let uuid = entity_from_nbt(2, DIM_OVERWORLD, &tag, &mut builder).unwrap();
        store.spawn_builder(2, uuid, &mut builder);
        let fish = store.get_comp::<AquaticMob>(2).unwrap();
        assert!(fish.from_bucket);
        assert_eq!(fish.name.as_deref(), Some("Fin"));
        assert_eq!(fish.variant, 2);
        assert_eq!(
            store.get_comp::<Collider>(2).unwrap().height,
            kind.dimensions().1 * 1.5
        );
    }

    #[test]
    fn baby_nbt_restores_species_specific_colliders() {
        for (kind, expected) in [
            (MobKind::Chicken, (0.15, 0.4)),
            (MobKind::Villager, (0.245, 0.98)),
            (MobKind::Zombie, (0.245, 0.98)),
            (MobKind::Piglin, (0.245, 0.98)),
        ] {
            let mut store = EntityStore::new();
            let uuid = Uuid::new_v4();
            store.with_spawn_builder(1, uuid, |b| {
                build_mob_entity(b, 1, uuid, DIM_OVERWORLD.to_owned(), kind, Vec3::ZERO);
            });
            let mut tag = entity_to_nbt(store.entity_ref(1).unwrap());
            if kind.uses_zombie_baby_nbt() {
                tag.insert("IsBaby", NbtTag::Byte(1));
            } else {
                tag.insert("Age", NbtTag::Int(-100));
            }
            let mut builder = hecs::EntityBuilder::new();
            let restored = entity_from_nbt(2, DIM_OVERWORLD, &tag, &mut builder).unwrap();
            store.spawn_builder(2, restored, &mut builder);
            assert!(store.get_comp::<Ageable>(2).unwrap().is_baby);
            let collider = store.get_comp::<Collider>(2).unwrap();
            assert_eq!((collider.half_width, collider.height), expected);
            let saved = entity_to_nbt(store.entity_ref(2).unwrap());
            if kind.uses_zombie_baby_nbt() {
                assert_eq!(saved.get_byte("IsBaby"), Some(1));
            } else {
                assert_eq!(saved.get_int("Age"), Some(-100));
            }
        }
    }

    #[test]
    fn skeleton_main_hand_roundtrips_and_controls_bow_goal() {
        let mut store = EntityStore::new();
        let skel_uuid = Uuid::new_v4();
        store.with_spawn_builder(7, skel_uuid, |b| {
            build_mob_entity(
                b,
                7,
                skel_uuid,
                DIM_OVERWORLD.to_owned(),
                MobKind::Skeleton,
                Vec3::new(1.5, -48.0, 2.5),
            );
        });
        assert!(store.get_comp::<HandEquipment>(7).unwrap().holds_bow());
        let sword = ItemStack::from_name("minecraft:stone_sword", 1).unwrap();
        store
            .query_one_mut::<&mut HandEquipment>(7)
            .unwrap()
            .main_hand = sword.clone();
        let tag = entity_to_nbt(store.entity_ref(7).unwrap());

        let mut builder = hecs::EntityBuilder::new();
        let restored_uuid =
            entity_from_nbt(8, DIM_OVERWORLD, &tag, &mut builder).expect("skeleton must restore");
        store.spawn_builder(8, restored_uuid, &mut builder);

        let hand = store.get_comp::<HandEquipment>(8).unwrap();
        assert_eq!(hand.main_hand, sword);
        assert!(!hand.holds_bow());
    }

    #[test]
    fn entity_nbt_roundtrips_position_ai_creeper_and_item_components() {
        let mut store = EntityStore::new();
        let pig_uuid = Uuid::new_v4();
        let target_uuid = Some(Uuid::new_v4());
        store.with_spawn_builder(1, pig_uuid, |b| {
            build_mob_entity(
                b,
                1,
                pig_uuid,
                DIM_OVERWORLD.to_owned(),
                MobKind::Pig,
                Vec3::new(1.5, -48.0, 2.5),
            );
        });
        store.query_one_mut::<&mut Transform>(1).unwrap().yaw = 90.0;
        store.set_velocity(1, Vec3::new(0.1, 0.0, -0.2));
        store.living_mut(1).unwrap().health = 6.0;
        let expected_path = vec![BlockPos::new(1, -48, 3), BlockPos::new(1, -48, 4)];
        {
            let (core, nav, combat) = store
                .query_one_mut::<(&mut MobCore, &mut MobNavigation, &mut MobCombatTarget)>(1)
                .unwrap();
            nav.path = expected_path.clone();
            nav.path_index = 1;
            nav.repath_cooldown = 7;
            core.attack_cooldown = 3;
            combat.target_uuid = target_uuid;
        }
        let pig_nbt = entity_to_nbt(store.entity_ref(1).unwrap());

        let mut builder = hecs::EntityBuilder::new();
        let restored_pig_uuid =
            entity_from_nbt(10, DIM_OVERWORLD, &pig_nbt, &mut builder).expect("pig must restore");
        store.spawn_builder(10, restored_pig_uuid, &mut builder);

        assert_eq!(restored_pig_uuid, pig_uuid);
        assert_eq!(store.position(10), Some(Vec3::new(1.5, -48.0, 2.5)));
        assert_eq!(store.transform(10).unwrap().yaw, 90.0);
        assert_eq!(store.velocity(10), Some(Vec3::new(0.1, 0.0, -0.2)));
        assert_eq!(store.living(10).unwrap().health, 6.0);
        assert_eq!(
            store.get_comp::<MobCore>(10).unwrap().mob_kind,
            MobKind::Pig
        );
        assert_eq!(store.get_comp::<MobCore>(10).unwrap().attack_cooldown, 3);
        {
            let nav = store.get_comp::<MobNavigation>(10).unwrap();
            assert_eq!(nav.path, expected_path);
            assert_eq!(nav.path_index, 1);
            assert_eq!(nav.repath_cooldown, 7);
            let combat = store.get_comp::<MobCombatTarget>(10).unwrap();
            assert_eq!(combat.target_uuid, target_uuid);
            assert_eq!(combat.target_entity, None);
        }

        // Powered creeper roundtrip
        let creeper_uuid = Uuid::new_v4();
        store.with_spawn_builder(3, creeper_uuid, |b| {
            build_mob_entity(
                b,
                3,
                creeper_uuid,
                DIM_OVERWORLD.to_owned(),
                MobKind::Creeper,
                Vec3::new(5.5, -48.0, 6.5),
            );
        });
        store.query_one_mut::<&mut CreeperState>(3).unwrap().powered = true;
        let creeper_nbt = entity_to_nbt(store.entity_ref(3).unwrap());
        let restored_creeper_uuid =
            entity_from_nbt(30, DIM_OVERWORLD, &creeper_nbt, &mut builder).unwrap();
        store.spawn_builder(30, restored_creeper_uuid, &mut builder);
        assert!(store.get_comp::<CreeperState>(30).unwrap().powered);

        // Dropped item with components roundtrip
        let mut sword = ItemStack::from_name("minecraft:diamond_sword", 1).unwrap();
        sword.components_mut().damage = Some(7);
        sword.components_mut().custom_name = Some("Excalibur".to_owned());
        let item_uuid = Uuid::new_v4();
        store.spawn_bundle(
            2,
            item_uuid,
            ItemBundle::new(
                2,
                item_uuid,
                DIM_OVERWORLD.to_owned(),
                sword,
                Vec3::new(3.5, -48.0, 4.5),
                10,
            ),
        );
        let item_nbt = entity_to_nbt(store.entity_ref(2).unwrap());
        let restored_item_uuid =
            entity_from_nbt(20, DIM_OVERWORLD, &item_nbt, &mut builder).expect("item must restore");
        store.spawn_builder(20, restored_item_uuid, &mut builder);
        let data = store.get_comp::<ItemEntityData>(20).unwrap();
        assert_eq!(data.stack.count, 1);
        assert_eq!(data.stack.components().damage, Some(7));
        assert_eq!(
            data.stack.components().custom_name.as_deref(),
            Some("Excalibur")
        );
        assert_eq!(data.pickup_delay_ticks, 10);
    }

    #[test]
    fn follow_range_attributes_roundtrip_and_missing_attributes_default_to_base() {
        let kind = MobKind::Zombie;
        let base = kind.follow_range();
        let uuid = Uuid::from_u128(0x1234_5678);
        let mut store = EntityStore::new();
        store.with_spawn_builder(1, uuid, |b| {
            build_mob_entity(b, 1, uuid, DIM_OVERWORLD.to_owned(), kind, Vec3::ZERO);
        });
        store
            .get_comp_mut::<MobCore>(1)
            .unwrap()
            .apply_random_spawn_bonus(uuid);
        let expected = store.get_comp::<MobCore>(1).unwrap().follow_range;
        assert_ne!(expected, base);

        let tag = entity_to_nbt(store.entity_ref(1).unwrap());
        let attributes = tag.get_list("attributes").expect("attributes list");
        assert_eq!(attributes.len(), 1);
        let NbtTag::Compound(attribute) = &attributes[0] else {
            panic!("attribute must be a compound");
        };
        assert_eq!(
            attribute.get_string("id"),
            Some(MobCore::FOLLOW_RANGE_ATTRIBUTE_ID)
        );
        assert_eq!(attribute.get_double("base"), Some(base));
        let modifiers = attribute.get_list("modifiers").unwrap();
        assert_eq!(modifiers.len(), 1);
        let NbtTag::Compound(modifier) = &modifiers[0] else {
            panic!("modifier must be a compound");
        };
        assert_eq!(
            modifier.get_string("id"),
            Some(MobCore::RANDOM_SPAWN_BONUS_ID)
        );
        assert_eq!(
            modifier.get_string("operation"),
            Some("add_multiplied_base")
        );
        assert!((modifier.get_double("amount").unwrap() - (expected / base - 1.0)).abs() < 1e-12);

        let mut builder = hecs::EntityBuilder::new();
        let restored_uuid = entity_from_nbt(2, DIM_OVERWORLD, &tag, &mut builder).unwrap();
        store.spawn_builder(2, restored_uuid, &mut builder);
        assert!((store.get_comp::<MobCore>(2).unwrap().follow_range - expected).abs() < 1e-12);

        let mut without_attributes = tag.clone();
        without_attributes.remove("attributes");
        let mut builder = hecs::EntityBuilder::new();
        let base_uuid =
            entity_from_nbt(3, DIM_OVERWORLD, &without_attributes, &mut builder).unwrap();
        store.spawn_builder(3, base_uuid, &mut builder);
        assert_eq!(store.get_comp::<MobCore>(3).unwrap().follow_range, base);

        // Modifier operations follow Paper's
        // ADD_VALUE -> ADD_MULTIPLIED_BASE -> ADD_MULTIPLIED_TOTAL evaluation.
        let mut modifiers = Vec::new();
        for (id, amount, operation) in [
            ("a", 2.0, "add_value"),
            ("b", 0.5, "add_multiplied_base"),
            ("c", 0.2, "add_multiplied_total"),
        ] {
            let mut m = NbtCompound::new();
            m.insert("id", NbtTag::String(id.to_owned()));
            m.insert("amount", NbtTag::Double(amount));
            m.insert("operation", NbtTag::String(operation.to_owned()));
            modifiers.push(NbtTag::Compound(m));
        }
        let mut attribute = NbtCompound::new();
        attribute.insert(
            "id",
            NbtTag::String(MobCore::FOLLOW_RANGE_ATTRIBUTE_ID.to_owned()),
        );
        attribute.insert("base", NbtTag::Double(base));
        attribute.insert("modifiers", NbtTag::List(modifiers));
        let mut with_modifiers = without_attributes.clone();
        with_modifiers.insert(
            "attributes",
            NbtTag::List(vec![NbtTag::Compound(attribute)]),
        );
        let mut builder = hecs::EntityBuilder::new();
        let modified_uuid =
            entity_from_nbt(4, DIM_OVERWORLD, &with_modifiers, &mut builder).unwrap();
        store.spawn_builder(4, modified_uuid, &mut builder);
        let expected_modified = (base + 2.0) + (base + 2.0) * 0.5;
        assert!(
            (store.get_comp::<MobCore>(4).unwrap().follow_range - expected_modified * 1.2).abs()
                < 1e-12
        );
    }

    #[test]
    fn legacy_anger_time_nbt_and_all_neutral_species_roundtrip() {
        let target_uuid = Uuid::from_u128(0xABCD_1234_5678_90EF);
        for name in [
            "minecraft:bee",
            "minecraft:enderman",
            "minecraft:iron_golem",
            "minecraft:polar_bear",
            "minecraft:wolf",
            "minecraft:zombified_piglin",
        ] {
            let kind = MobKind::by_name(name).unwrap();
            assert!(kind.uses_persistent_anger(), "{name}");
            let mut store = EntityStore::new();
            let mob_uuid = Uuid::new_v4();
            store.with_spawn_builder(1, mob_uuid, |b| {
                build_mob_entity(b, 1, mob_uuid, DIM_OVERWORLD.to_owned(), kind, Vec3::ZERO);
            });
            let mut legacy = entity_to_nbt(store.entity_ref(1).unwrap());
            assert_eq!(legacy.get_long("anger_end_time"), Some(-1), "{name}");
            legacy.remove("anger_end_time");
            legacy.insert("AngerTime", NbtTag::Int(240));
            legacy.insert("AngryAt", NbtTag::IntArray(uuid_to_int_array(target_uuid)));

            let mut builder = hecs::EntityBuilder::new();
            let loaded_uuid =
                entity_from_nbt_at(2, DIM_OVERWORLD, &legacy, 1_000, &mut builder).unwrap();
            store.spawn_builder(2, loaded_uuid, &mut builder);
            {
                let combat = store.get_comp::<MobCombatTarget>(2).unwrap();
                assert_eq!(combat.anger_end_time, 1_240, "{name}");
                assert_eq!(combat.angry_at, Some(target_uuid), "{name}");
            }

            // When both `anger_end_time` and `AngerTime` are present, `anger_end_time` wins.
            let mut mixed = legacy.clone();
            mixed.insert("anger_end_time", NbtTag::Long(5_555));
            let mut builder = hecs::EntityBuilder::new();
            let loaded_uuid =
                entity_from_nbt_at(3, DIM_OVERWORLD, &mixed, 1_000, &mut builder).unwrap();
            store.spawn_builder(3, loaded_uuid, &mut builder);
            assert_eq!(
                store.get_comp::<MobCombatTarget>(3).unwrap().anger_end_time,
                5_555,
                "{name}"
            );

            // Re-saving writes Paper's current `anger_end_time` + `angry_at` schema.
            let resaved = entity_to_nbt(store.entity_ref(2).unwrap());
            assert_eq!(resaved.get_long("anger_end_time"), Some(1_240), "{name}");
            assert_eq!(
                resaved.get("angry_at"),
                Some(&NbtTag::IntArray(uuid_to_int_array(target_uuid))),
                "{name}"
            );
        }
    }
}
