//! Unified damage pipeline (`apply_damage_to_player` / `process_damage_system`),
//! melee combat (`apply_attack`), and entity interaction (`apply_interact_entity`).
//!
//! All damage sources — melee PvP, fall damage, void, starvation, fire, lava,
//! drowning, and suffocation — flow through the same vanilla-26.3 damage
//! resolution rules (10-tick hurt invulnerability with higher-damage override,
//! armor mitigation & durability consumption, knockback velocity, `DamageEvent`
//! + `HurtAnimation`, hurt/death sounds, inventory drop scatter, and death chat).
use crate::{
    game::{
        DamageCause, HURT_INVULNERABILITY_TICKS, Hand,
        components::{
            BoundingBox, CombatState, EntityUuid, EnvironmentState, Experience, Health, Hunger,
            MAX_AIR_SUPPLY, MovementState, NetworkEntityId, PlayerActivity, PlayerInventory,
            PlayerMarker, PlayerProfile, PlayerViewState, Position, Rotation, add_exhaustion,
            player_eye_position,
        },
        events::{DamageMsg, SpawnDropMsg},
        io::GameOutput,
        resources::{DirtyInventories, EntityRegistry, OutputQueue, TickClock, VoxelWorld},
        rules::{
            armor_durability_damage, attack_strength_scale, damage_after_armor, knockback_velocity,
            scale_attack_damage, weapon_stats,
        },
    },
    protocol::packets::play::SoundSource,
    registry_data::damage_type_id,
};
use bevy_ecs::{
    prelude::{MessageReader, MessageWriter, Query, Res, ResMut, With},
    query::QueryData,
    system::SystemParam,
};
use uuid::Uuid;

/// Vanilla 26.3 base melee reach (3.0) + `ServerGamePacketListenerImpl` server leniency (3.0).
const MAX_MELEE_REACH: f64 = 6.0;

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct DamageablePlayer {
    pub(crate) uuid: &'static EntityUuid,
    pub(crate) net_id: &'static NetworkEntityId,
    pub(crate) profile: &'static PlayerProfile,
    pub(crate) pos: &'static Position,
    pub(crate) rot: &'static Rotation,
    pub(crate) bbox: &'static BoundingBox,
    pub(crate) movement: &'static mut MovementState,
    pub(crate) health: &'static mut Health,
    pub(crate) hunger: &'static mut Hunger,
    pub(crate) combat: &'static mut CombatState,
    pub(crate) env: &'static mut EnvironmentState,
    pub(crate) xp: &'static mut Experience,
    pub(crate) activity: &'static mut PlayerActivity,
    pub(crate) inv: &'static mut PlayerInventory,
    pub(crate) view: &'static PlayerViewState,
}

#[derive(SystemParam)]
pub(crate) struct CombatCtx<'w, 's> {
    pub(crate) clock: Res<'w, TickClock>,
    pub(crate) world: Res<'w, VoxelWorld>,
    pub(crate) registry: Res<'w, EntityRegistry>,
    pub(crate) players: Query<'w, 's, DamageablePlayer, With<PlayerMarker>>,
    pub(crate) drops: MessageWriter<'w, SpawnDropMsg>,
    pub(crate) dirty_inventories: ResMut<'w, DirtyInventories>,
    pub(crate) out: ResMut<'w, OutputQueue>,
}

/// Outcome of running a damage event through the unified damage pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DamageOutcome {
    pub applied: bool,
    pub died: bool,
}

/// Canonical unified damage resolver for a player entity (mirrors vanilla 26.3
/// `LivingEntity.hurtServer` + `actuallyHurt` + `CombatRules` + `die`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_damage_to_player(
    uuid: Uuid,
    entity_id: i32,
    profile: &PlayerProfile,
    pos: Position,
    movement: &mut MovementState,
    health: &mut Health,
    hunger: &Hunger,
    env: &mut EnvironmentState,
    xp: &mut Experience,
    activity: &mut PlayerActivity,
    inv: &mut PlayerInventory,
    amount: f32,
    cause: &DamageCause,
    tick: u64,
    drops: &mut MessageWriter<'_, SpawnDropMsg>,
    dirty_inventories: &mut DirtyInventories,
    out: &mut OutputQueue,
) -> DamageOutcome {
    if !profile.is_survival() || health.dead || health.current <= 0.0 {
        return DamageOutcome {
            applied: false,
            died: false,
        };
    }
    if amount <= 0.0 || !amount.is_finite() {
        return DamageOutcome {
            applied: false,
            died: false,
        };
    }

    // Vanilla 10-tick hurt invulnerability window with higher-damage differential override
    // (`LivingEntity.hurtServer`, lines 1486-1521).
    let in_invuln = health
        .last_hurt_tick
        .is_some_and(|last| tick.saturating_sub(last) < HURT_INVULNERABILITY_TICKS);
    let (raw_damage, full_hit) = if in_invuln {
        if amount <= health.last_hurt_amount {
            return DamageOutcome {
                applied: false,
                died: false,
            };
        }
        let delta = amount - health.last_hurt_amount;
        health.last_hurt_amount = amount;
        (delta, false)
    } else {
        health.last_hurt_tick = Some(tick);
        health.last_hurt_amount = amount;
        (amount, true)
    };

    // Armor mitigation & durability consumption (`CombatRules.getDamageAfterAbsorb` + `doHurtEquipment`).
    let (total_armor, total_toughness, kb_resistance) = inv.0.armor_totals();
    let final_damage = if cause.bypasses_armor() {
        raw_damage
    } else {
        let armor_dmg = armor_durability_damage(raw_damage);
        let (armor_changed, armor_broke) = inv.0.damage_armor(armor_dmg);
        if armor_changed {
            dirty_inventories.mark(uuid);
        }
        if armor_broke {
            out.push(GameOutput::PlayerEquipmentChanged {
                uuid,
                entity_id,
                main_hand: inv.0.hand(Hand::Main),
                off_hand: inv.0.hand(Hand::Off),
                armor: inv.0.armor_equipment(),
            });
            out.push(GameOutput::PlaySound {
                position: pos.0,
                sound_id: "minecraft:entity.item.break",
                source: SoundSource::Players,
                volume: 0.8,
                pitch: 0.9,
            });
        }
        damage_after_armor(raw_damage, total_armor, total_toughness)
    };

    health.current = (health.current - final_damage).max(0.0);
    let died = health.current <= 0.0;
    if died {
        movement.fall_distance = 0.0;
    }

    // Emit `PlayerVitalsUpdated` (health/food/saturation).
    out.push(GameOutput::PlayerVitalsUpdated {
        uuid,
        health: health.current,
        food: hunger.food,
        saturation: hunger.saturation,
    });

    if full_hit {
        let dtype_id = damage_type_id(cause.damage_type_key())
            .or_else(|| damage_type_id("minecraft:generic"))
            .unwrap_or(0);
        let (attacker_entity_id, source_pos, hurt_yaw) = match cause {
            DamageCause::Melee {
                attacker_entity_id,
                source_pos,
                ..
            } => {
                let dx = source_pos[0] - pos.0[0];
                let dz = source_pos[2] - pos.0[2];
                let yaw = (dz.atan2(dx).to_degrees() as f32) - 90.0;
                (Some(*attacker_entity_id), Some(*source_pos), yaw)
            }
            _ => (None, None, 0.0),
        };
        out.push(GameOutput::PlayerHurt {
            uuid,
            entity_id,
            damage_type_id: dtype_id,
            attacker_entity_id,
            source_pos,
            yaw: hurt_yaw,
        });

        // Knockback velocity for melee hits (vanilla base power 0.4 + sprint extra 0.5).
        if !cause.no_knockback()
            && let DamageCause::Melee {
                source_pos,
                sprint_knockback,
                attacker_yaw,
                ..
            } = cause
        {
            let xd = source_pos[0] - pos.0[0];
            let zd = source_pos[2] - pos.0[2];
            let mut kb = knockback_velocity(
                [0.0; 3],
                movement.on_ground,
                0.4,
                xd,
                zd,
                f64::from(kb_resistance),
            );
            if *sprint_knockback {
                let rad = f64::from(*attacker_yaw).to_radians();
                kb = knockback_velocity(
                    kb,
                    movement.on_ground,
                    0.5,
                    rad.sin(),
                    -rad.cos(),
                    f64::from(kb_resistance),
                );
            }
            out.push(GameOutput::PlayerKnockback {
                uuid,
                entity_id,
                velocity: kb,
            });
        }
    }

    if died {
        health.dead = true;
        *activity = PlayerActivity::default();
        let was_on_fire = env.fire_ticks > 0;
        env.fire_ticks = 0;
        env.air_supply = MAX_AIR_SUPPLY;
        if was_on_fire {
            out.push(GameOutput::PlayerMetadataChanged {
                uuid,
                entity_id,
                on_fire: false,
                sneaking: movement.sneaking,
                sprinting: movement.sprinting,
                air_supply: Some(i32::from(MAX_AIR_SUPPLY)),
            });
        }
        *xp = Experience::default();
        out.push(GameOutput::PlayerExperienceUpdated {
            uuid,
            progress: 0.0,
            level: 0,
            total: 0,
        });

        let dropped = inv.0.drain_all();
        let main_hand = inv.0.hand(Hand::Main);
        let off_hand = inv.0.hand(Hand::Off);
        let armor = inv.0.armor_equipment();
        let drop_pos = [pos.0[0], pos.0[1] + 0.5, pos.0[2]];
        for stack in dropped {
            drops.write(SpawnDropMsg::scatter(drop_pos, stack, 40));
        }
        dirty_inventories.mark(uuid);
        out.push(GameOutput::PlayerEquipmentChanged {
            uuid,
            entity_id,
            main_hand,
            off_hand,
            armor,
        });
        out.push(GameOutput::PlaySound {
            position: pos.0,
            sound_id: "minecraft:entity.player.death",
            source: SoundSource::Players,
            volume: 1.0,
            pitch: 1.0,
        });
        out.push(GameOutput::BroadcastSystemChat(
            cause.death_message(&profile.name),
        ));
    } else if full_hit {
        out.push(GameOutput::PlaySound {
            position: pos.0,
            sound_id: cause.hurt_sound(final_damage),
            source: SoundSource::Players,
            volume: 1.0,
            pitch: 1.0,
        });
    }

    DamageOutcome {
        applied: true,
        died,
    }
}

/// ECS system draining cross-system `DamageMsg` events (starvation, fire, lava,
/// drowning, suffocation, void, and future mob/projectile attacks).
pub(crate) fn process_damage_system(
    mut messages: MessageReader<DamageMsg>,
    clock: Res<TickClock>,
    mut players: Query<DamageablePlayer, With<PlayerMarker>>,
    mut drops: MessageWriter<SpawnDropMsg>,
    mut dirty_inventories: ResMut<DirtyInventories>,
    mut out: ResMut<OutputQueue>,
) {
    let tick = clock.tick;
    let pending: Vec<DamageMsg> = messages.read().cloned().collect();
    for msg in pending {
        let Ok(mut p) = players.get_mut(msg.target) else {
            continue;
        };
        apply_damage_to_player(
            p.uuid.0,
            p.net_id.0,
            p.profile,
            *p.pos,
            &mut p.movement,
            &mut p.health,
            &p.hunger,
            &mut p.env,
            &mut p.xp,
            &mut p.activity,
            &mut p.inv,
            msg.amount,
            &msg.cause,
            tick,
            &mut drops,
            &mut dirty_inventories,
            &mut out,
        );
    }
}

/// Handle `ServerboundAttackPacket` (PvP melee combat, aligned with vanilla 26.3
/// `ServerGamePacketListenerImpl.handleAttack` + `Player.attack`).
pub(crate) fn apply_attack(ctx: &mut CombatCtx, attacker_uuid: Uuid, target_entity_id: i32) {
    let tick = ctx.clock.tick;
    let Some(&attacker_entity) = ctx.registry.players.get(&attacker_uuid) else {
        return;
    };
    let Some(&target_entity) = ctx.registry.by_net_id.get(&target_entity_id) else {
        return;
    };
    if attacker_entity == target_entity {
        return;
    }

    // Snapshot attacker combat inputs & validate reach against target AABB.
    let (
        attacker_net_id,
        attacker_name,
        attacker_pos,
        attacker_yaw,
        attacker_survival,
        scale,
        base_damage,
        durability_cost,
        critical,
        sprint_knockback,
        target_pos,
    ) = {
        let Ok([attacker, target]) = ctx.players.get_many([attacker_entity, target_entity]) else {
            return;
        };
        if !attacker.profile.can_interact()
            || attacker.health.dead
            || attacker.view.pending_teleport
            || target.health.dead
        {
            return;
        }
        // Server-side reach check: distance from attacker eye to target AABB <= 6.0.
        let eye = player_eye_position(*attacker.pos);
        let target_aabb = target.bbox.aabb_at(*target.pos);
        let dist_sq: f64 = (0..3)
            .map(|i| {
                let c = eye[i].clamp(target_aabb.min[i], target_aabb.max[i]);
                (eye[i] - c).powi(2)
            })
            .sum();
        if dist_sq > MAX_MELEE_REACH * MAX_MELEE_REACH {
            return;
        }

        let weapon = attacker.inv.0.hand(Hand::Main);
        let stats = weapon_stats(weapon.map(|s| s.item));
        let ticks_since = tick.saturating_sub(attacker.combat.last_attack_tick);
        let scale = attack_strength_scale(ticks_since, stats.attack_speed);
        let full_strength = scale > 0.9;
        let sprint_knockback = attacker.movement.sprinting && full_strength;
        let attacker_in_water = ctx
            .world
            .0
            .query_fluid(attacker.bbox.aabb_at(*attacker.pos))
            .in_water;
        let critical = full_strength
            && attacker.movement.fall_distance > 0.0
            && !attacker.movement.on_ground
            && !attacker.movement.sprinting
            && !attacker_in_water;
        let mut dmg = scale_attack_damage(stats.attack_damage, scale);
        if critical {
            dmg *= 1.5;
        }
        (
            attacker.net_id.0,
            attacker.profile.name.clone(),
            *attacker.pos,
            attacker.rot.yaw,
            attacker.profile.is_survival(),
            scale,
            dmg,
            stats.durability_cost,
            critical,
            sprint_knockback,
            *target.pos,
        )
    };

    // Reset attacker cooldown immediately (even if target was invulnerable/Creative).
    if let Ok(mut attacker) = ctx.players.get_mut(attacker_entity) {
        attacker.combat.last_attack_tick = tick;
    }

    let cause = DamageCause::Melee {
        attacker: attacker_uuid,
        attacker_entity_id: attacker_net_id,
        attacker_name,
        critical,
        sprint_knockback,
        source_pos: attacker_pos.0,
        attacker_yaw,
    };

    let outcome = if let Ok(mut target) = ctx.players.get_mut(target_entity) {
        apply_damage_to_player(
            target.uuid.0,
            target.net_id.0,
            target.profile,
            *target.pos,
            &mut target.movement,
            &mut target.health,
            &target.hunger,
            &mut target.env,
            &mut target.xp,
            &mut target.activity,
            &mut target.inv,
            base_damage,
            &cause,
            tick,
            &mut ctx.drops,
            &mut ctx.dirty_inventories,
            &mut ctx.out,
        )
    } else {
        DamageOutcome {
            applied: false,
            died: false,
        }
    };

    if outcome.applied {
        // Post-attack attacker side effects: exhaustion, weapon durability, sprint interrupt, sounds & crit particles.
        if let Ok(mut attacker) = ctx.players.get_mut(attacker_entity) {
            if attacker_survival {
                add_exhaustion(&mut attacker.hunger, true, false, 0.1);
                if durability_cost > 0
                    && attacker.inv.0.damage_hand(Hand::Main, durability_cost)
                        == crate::game::ClickResult::Changed
                {
                    ctx.dirty_inventories.mark(attacker_uuid);
                    ctx.out.push(GameOutput::PlayerEquipmentChanged {
                        uuid: attacker_uuid,
                        entity_id: attacker.net_id.0,
                        main_hand: attacker.inv.0.hand(Hand::Main),
                        off_hand: attacker.inv.0.hand(Hand::Off),
                        armor: attacker.inv.0.armor_equipment(),
                    });
                }
            }
            if sprint_knockback && attacker.movement.sprinting {
                attacker.movement.sprinting = false;
                ctx.out.push(GameOutput::PlayerMetadataChanged {
                    uuid: attacker_uuid,
                    entity_id: attacker.net_id.0,
                    on_fire: attacker.env.fire_ticks > 0,
                    sneaking: attacker.movement.sneaking,
                    sprinting: false,
                    air_supply: None,
                });
            }
        }
        if sprint_knockback {
            ctx.out.push(GameOutput::PlaySound {
                position: attacker_pos.0,
                sound_id: "minecraft:entity.player.attack.knockback",
                source: SoundSource::Players,
                volume: 1.0,
                pitch: 1.0,
            });
        }
        if critical {
            ctx.out.push(GameOutput::PlaySound {
                position: attacker_pos.0,
                sound_id: "minecraft:entity.player.attack.crit",
                source: SoundSource::Players,
                volume: 1.0,
                pitch: 1.0,
            });
            if let Ok(target) = ctx.players.get(target_entity) {
                ctx.out.push(GameOutput::EntityAnimated {
                    uuid: target.uuid.0,
                    entity_id: target.net_id.0,
                    animation: 1, // critical hit particle burst
                });
            }
        } else {
            ctx.out.push(GameOutput::PlaySound {
                position: target_pos.0,
                sound_id: if scale > 0.9 {
                    "minecraft:entity.player.attack.strong"
                } else {
                    "minecraft:entity.player.attack.weak"
                },
                source: SoundSource::Players,
                volume: 1.0,
                pitch: 1.0,
            });
        }
    } else {
        ctx.out.push(GameOutput::PlaySound {
            position: attacker_pos.0,
            sound_id: "minecraft:entity.player.attack.nodamage",
            source: SoundSource::Players,
            volume: 1.0,
            pitch: 1.0,
        });
    }
}

/// Handle `ServerboundInteractPacket` (right-click on an entity).
/// Currently syncs secondary-action sneak flag and validates reach; extensible
/// for future mob feeding/shearing/trading interactions.
pub(crate) fn apply_interact_entity(
    ctx: &mut CombatCtx,
    actor_uuid: Uuid,
    target_entity_id: i32,
    _hand: i32,
    _location: [f64; 3],
    sneaking: bool,
) {
    let Some(&actor_entity) = ctx.registry.players.get(&actor_uuid) else {
        return;
    };
    let Some(&target_entity) = ctx.registry.by_net_id.get(&target_entity_id) else {
        return;
    };
    if actor_entity == target_entity {
        return;
    }
    if let Ok(mut actor) = ctx.players.get_mut(actor_entity)
        && actor.movement.sneaking != sneaking
    {
        actor.movement.sneaking = sneaking;
        ctx.out.push(GameOutput::PlayerMetadataChanged {
            uuid: actor_uuid,
            entity_id: actor.net_id.0,
            on_fire: actor.env.fire_ticks > 0,
            sneaking,
            sprinting: actor.movement.sprinting,
            air_supply: None,
        });
    }
}
