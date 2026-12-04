//! Unified damage pipeline (`ServerLevel::hurt` / `hurt_entity` / `process_damage_system`),
//! PvP melee combat (`apply_attack`), and entity interaction (`apply_interact_entity`).
//!
//! All damage sources — melee PvP, fall damage, void, starvation, fire, lava,
//! drowning, and suffocation — flow through `ServerLevel::hurt(target, amount, cause)`
//! mirroring vanilla 26.3 `LivingEntity.hurtServer(ServerLevel, DamageSource, float)`.
use crate::{
    game::{
        DamageCause, HURT_INVULNERABILITY_TICKS, Hand, MobCategory, ServerLevel,
        components::{
            BoundingBox, CombatState, EntityUuid, EnvironmentState, Experience, Health, Hunger,
            MAX_AIR_SUPPLY, MobAiState, MobType, MovementState, NetworkEntityId, PhysicsBody,
            PlayerActivity, PlayerInventory, PlayerProfile, PlayerViewState, Position, Rotation,
            Velocity, add_exhaustion, player_eye_position,
        },
        events::{DamageMsg, SpawnDropMsg},
        io::{GameOutput, WorldEntitySync},
        resources::{DirtyInventories, EntityRegistry, OutputQueue},
        rules::{
            armor_durability_damage, attack_strength_scale, damage_after_armor, knockback_velocity,
            scale_attack_damage, weapon_stats,
        },
        systems::mobs::MOB_DEATH_TICKS,
    },
    protocol::packets::{
        play::{HurtAnimation, PlayerCombatKill, SoundSource},
        play_entities::{DamageEvent, EntityAnimation, EntityVelocity},
    },
    registry_data::damage_type_id,
};
use bevy_ecs::prelude::{Entity, Messages, World};
use uuid::Uuid;

/// Vanilla 26.3 base melee reach (3.0) + `ServerGamePacketListenerImpl` server leniency (3.0).
const MAX_MELEE_REACH: f64 = 6.0;

/// Outcome of running a damage event through the unified damage pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DamageOutcome {
    pub applied: bool,
    pub died: bool,
}

impl DamageOutcome {
    const IGNORED: Self = Self {
        applied: false,
        died: false,
    };
}

/// Canonical unified damage resolver (`LivingEntity.hurtServer` + `actuallyHurt` + `CombatRules` + `die`).
///
/// Separates generic living-entity damage resolution (invulnerability window,
/// armor mitigation, damage/hurt packets, knockback, hurt/death sounds) from
/// player-specific death side effects (`PlayerCombatKill`, inventory scatter,
/// death chat) so future non-player mobs can share the exact same pipeline.
pub(crate) fn hurt_entity(
    level: &mut ServerLevel<'_>,
    target: Entity,
    amount: f32,
    cause: &DamageCause,
) -> DamageOutcome {
    if amount <= 0.0 || !amount.is_finite() {
        return DamageOutcome::IGNORED;
    }

    // Player-specific survival gate (non-player living entities have no `PlayerProfile`).
    let player_name = match level.get::<PlayerProfile>(target) {
        Some(profile) if !profile.is_survival() => return DamageOutcome::IGNORED,
        Some(profile) => Some(profile.name.clone()),
        None => None,
    };

    let Some(entity_id) = level.get::<NetworkEntityId>(target).map(|id| id.0) else {
        return DamageOutcome::IGNORED;
    };
    let uuid = level.get::<EntityUuid>(target).map(|u| u.0);
    let Some(pos) = level.get::<Position>(target).copied() else {
        return DamageOutcome::IGNORED;
    };
    let victim_yaw = level.get::<Rotation>(target).map_or(0.0, |r| r.yaw);
    let mob_kind = level.get::<MobType>(target).map(|m| m.0);
    let is_player = player_name.is_some();
    let on_ground = level
        .get::<MovementState>(target)
        .map(|m| m.on_ground)
        .or_else(|| level.get::<PhysicsBody>(target).map(|b| b.on_ground))
        .unwrap_or(false);
    let tick = level.tick();

    // 1. Vanilla 10-tick hurt invulnerability window with higher-damage differential override
    //    (`LivingEntity.hurtServer`).
    let (raw_damage, full_hit) = {
        let Some(mut health) = level.get_mut::<Health>(target) else {
            return DamageOutcome::IGNORED;
        };
        if health.dead || health.current <= 0.0 {
            return DamageOutcome::IGNORED;
        }
        let in_invuln = health
            .last_hurt_tick
            .is_some_and(|last| tick.saturating_sub(last) < HURT_INVULNERABILITY_TICKS);
        if in_invuln {
            if amount <= health.last_hurt_amount {
                return DamageOutcome::IGNORED;
            }
            let delta = amount - health.last_hurt_amount;
            health.last_hurt_amount = amount;
            (delta, false)
        } else {
            health.last_hurt_tick = Some(tick);
            health.last_hurt_amount = amount;
            (amount, true)
        }
    };

    // 2. Armor mitigation & durability consumption (`CombatRules.getDamageAfterAbsorb` + `doHurtEquipment`).
    let (total_armor, total_toughness, kb_resistance) =
        if let Some(inv) = level.get::<PlayerInventory>(target) {
            inv.armor_totals()
        } else if let Some(kind) = mob_kind {
            (kind.stats().armor, 0.0, 0.0)
        } else {
            (0.0, 0.0, 0.0)
        };
    let final_damage = if cause.bypasses_armor() {
        raw_damage
    } else {
        let armor_dmg = armor_durability_damage(raw_damage);
        let (armor_changed, armor_broke) = level
            .get_mut::<PlayerInventory>(target)
            .map_or((false, false), |mut inv| inv.damage_armor(armor_dmg));
        if armor_changed {
            level.mark_inventory_dirty(target);
        }
        if armor_broke {
            level.play_sound(
                "minecraft:entity.item.break",
                SoundSource::Players,
                pos.0,
                0.8,
                0.9,
            );
        }
        damage_after_armor(raw_damage, total_armor, total_toughness)
    };

    // 3. Apply final health loss.
    let died = {
        let mut health = level.get_mut::<Health>(target).expect("health exists");
        health.current = (health.current - final_damage).max(0.0);
        let died = health.current <= 0.0;
        if died {
            health.dead = true;
        }
        died
    };
    if died && let Some(mut movement) = level.get_mut::<MovementState>(target) {
        movement.fall_distance = 0.0;
    }

    // 4. Broadcast hurt/damage packets and melee knockback velocity on full hits.
    if full_hit {
        let dtype_id = damage_type_id(cause.damage_type_key())
            .or_else(|| damage_type_id("minecraft:generic"))
            .unwrap_or(0);
        let (attacker_entity_id, source_pos, hurt_yaw) = match cause {
            DamageCause::Melee {
                attacker_entity_id,
                source_pos,
                ..
            }
            | DamageCause::MobAttack {
                attacker_entity_id,
                source_pos,
                ..
            } => {
                let dx = source_pos[0] - pos.0[0];
                let dz = source_pos[2] - pos.0[2];
                // Vanilla `Player.indicateDamage(xd, zd)`: relative angle to victim facing.
                let yaw = (dz.atan2(dx).to_degrees() as f32) - victim_yaw;
                (Some(*attacker_entity_id), Some(*source_pos), yaw)
            }
            _ => (None, None, 0.0),
        };
        let damage_pkt = DamageEvent::new(
            entity_id,
            dtype_id,
            attacker_entity_id,
            attacker_entity_id,
            source_pos,
        );
        let hurt_pkt = HurtAnimation::new(entity_id, hurt_yaw);
        {
            let mut out = level.resource_mut::<OutputQueue>();
            if is_player {
                if let Some(target_uuid) = uuid {
                    out.broadcast_viewers(target_uuid, true, damage_pkt);
                    out.broadcast_viewers(target_uuid, true, hurt_pkt);
                }
            } else {
                out.push(GameOutput::WorldEntity(WorldEntitySync::Event {
                    entity_id,
                    packet: Box::new(damage_pkt.into()),
                }));
                out.push(GameOutput::WorldEntity(WorldEntitySync::Event {
                    entity_id,
                    packet: Box::new(hurt_pkt.into()),
                }));
            }
        }

        // Vanilla base knockback (0.4) + sprint extra knockback (0.5), skipped if 100% kb resistant.
        if !cause.no_knockback() && kb_resistance < 1.0 {
            let kb_input = match cause {
                DamageCause::Melee {
                    source_pos,
                    sprint_knockback,
                    attacker_yaw,
                    ..
                } => Some((*source_pos, *sprint_knockback, *attacker_yaw)),
                DamageCause::MobAttack { source_pos, .. } => Some((*source_pos, false, 0.0)),
                _ => None,
            };
            if let Some((source_pos, sprint_knockback, attacker_yaw)) = kb_input {
                let xd = source_pos[0] - pos.0[0];
                let zd = source_pos[2] - pos.0[2];
                let current_vel = level.get::<Velocity>(target).map_or([0.0; 3], |v| v.0);
                let mut kb = knockback_velocity(
                    current_vel,
                    on_ground,
                    0.4,
                    xd,
                    zd,
                    f64::from(kb_resistance),
                );
                if sprint_knockback {
                    let rad = f64::from(attacker_yaw).to_radians();
                    kb = knockback_velocity(
                        kb,
                        on_ground,
                        0.5,
                        rad.sin(),
                        -rad.cos(),
                        f64::from(kb_resistance),
                    );
                }
                if is_player {
                    if let Some(target_uuid) = uuid {
                        level.resource_mut::<OutputQueue>().broadcast_viewers(
                            target_uuid,
                            true,
                            EntityVelocity::new(entity_id, kb),
                        );
                    }
                } else {
                    if let Some(mut vel) = level.get_mut::<Velocity>(target) {
                        vel.0 = kb;
                    }
                    level
                        .resource_mut::<OutputQueue>()
                        .push(GameOutput::WorldEntity(WorldEntitySync::Event {
                            entity_id,
                            packet: Box::new(EntityVelocity::new(entity_id, kb).into()),
                        }));
                }
            }
        }

        // Passive mobs panic and flee away from their attacker when hurt.
        if !died
            && let Some(kind) = mob_kind
            && kind.category() == MobCategory::Passive
            && let Some(mut ai) = level.get_mut::<MobAiState>(target)
        {
            let (dx, dz) = match cause {
                DamageCause::Melee { source_pos, .. } | DamageCause::MobAttack { source_pos, .. } => {
                    (pos.0[0] - source_pos[0], pos.0[2] - source_pos[2])
                }
                _ => (1.0, 0.0),
            };
            let len = (dx * dx + dz * dz).sqrt();
            ai.panic_dir = if len > 1e-4 {
                [dx / len, dz / len]
            } else {
                [1.0, 0.0]
            };
            ai.panic_ticks = 80;
            ai.wander_target = None;
        }
    }

    // 5. Death cleanup & audio-visual feedback.
    if died {
        let was_on_fire = level
            .get::<EnvironmentState>(target)
            .is_some_and(|e| e.fire_ticks > 0);
        if let Some(mut activity) = level.get_mut::<PlayerActivity>(target) {
            *activity = PlayerActivity::default();
        }
        if let Some(mut env) = level.get_mut::<EnvironmentState>(target) {
            env.fire_ticks = 0;
            env.air_supply = MAX_AIR_SUPPLY;
        }
        if let Some(mut xp) = level.get_mut::<Experience>(target) {
            *xp = Experience::default();
        }
        if let Some(dropped) = level
            .get_mut::<PlayerInventory>(target)
            .map(|mut inv| inv.drain_all())
        {
            let drop_pos = [pos.0[0], pos.0[1] + 0.5, pos.0[2]];
            for stack in dropped {
                level.spawn_drop(SpawnDropMsg::scatter(drop_pos, stack, 40));
            }
            level.mark_inventory_dirty(target);
        }

        if let Some(kind) = mob_kind {
            if let Some(mut ai) = level.get_mut::<MobAiState>(target) {
                ai.death_ticks = MOB_DEATH_TICKS;
                ai.target_player = None;
                ai.wander_target = None;
                ai.panic_ticks = 0;
            }
            let killed_by_player = matches!(cause, DamageCause::Melee { .. });
            let drop_pos = [pos.0[0], pos.0[1] + 0.5, pos.0[2]];
            let mut rng = rand::thread_rng();
            for stack in kind.death_drops(was_on_fire, killed_by_player, &mut rng) {
                level.spawn_drop(SpawnDropMsg::scatter(drop_pos, stack, 10));
            }
            let source = match kind.category() {
                MobCategory::Passive => SoundSource::Neutral,
                MobCategory::Hostile => SoundSource::Hostile,
            };
            level.play_sound(kind.stats().death_sound, source, pos.0, 1.0, 1.0);
        } else {
            level.play_sound(
                "minecraft:entity.player.death",
                SoundSource::Players,
                pos.0,
                1.0,
                1.0,
            );
            if let Some(name) = player_name {
                let death_msg = cause.death_message(&name);
                if let Some(target_uuid) = uuid {
                    level.send_to(
                        target_uuid,
                        PlayerCombatKill {
                            player_id: entity_id,
                            message: death_msg.clone(),
                        },
                    );
                }
                level.broadcast_chat(death_msg);
            }
        }
    } else if full_hit {
        if let Some(kind) = mob_kind {
            let source = match kind.category() {
                MobCategory::Passive => SoundSource::Neutral,
                MobCategory::Hostile => SoundSource::Hostile,
            };
            level.play_sound(kind.stats().hurt_sound, source, pos.0, 1.0, 1.0);
        } else {
            level.play_sound(
                cause.hurt_sound(final_damage),
                SoundSource::Players,
                pos.0,
                1.0,
                1.0,
            );
        }
    }

    DamageOutcome {
        applied: true,
        died,
    }
}

/// ECS system draining cross-system `DamageMsg` events (starvation, fire, lava,
/// drowning, suffocation, void, and future mob/projectile attacks).
pub(crate) fn process_damage_system(world: &mut World) {
    let pending: Vec<DamageMsg> = {
        let mut msgs = world.resource_mut::<Messages<DamageMsg>>();
        msgs.drain().collect()
    };
    if pending.is_empty() {
        return;
    }
    let mut level = ServerLevel(world);
    for msg in pending {
        level.hurt(msg.target, msg.amount, &msg.cause);
    }
}

/// Handle `ServerboundAttackPacket` (PvP melee combat, aligned with vanilla 26.3
/// `ServerGamePacketListenerImpl.handleAttack` + `Player.attack`).
pub(crate) fn apply_attack(world: &mut World, attacker_uuid: Uuid, target_entity_id: i32) {
    let mut level = ServerLevel(world);
    let tick = level.tick();
    let (attacker_entity, target_entity) = {
        let reg = level.resource::<EntityRegistry>();
        let Some(&attacker) = reg.players.get(&attacker_uuid) else {
            return;
        };
        let Some(&target) = reg.by_net_id.get(&target_entity_id) else {
            return;
        };
        (attacker, target)
    };
    if attacker_entity == target_entity {
        return;
    }

    let terrain = level.terrain();

    // Validate reach + line-of-sight and compute attack strength / crit / sprint state.
    let (Some(attacker_profile), Some(attacker_health), Some(attacker_view)) = (
        level.get::<PlayerProfile>(attacker_entity),
        level.get::<Health>(attacker_entity),
        level.get::<PlayerViewState>(attacker_entity),
    ) else {
        return;
    };
    if !attacker_profile.can_interact()
        || attacker_health.dead
        || attacker_view.pending_teleport
        || level
            .get::<Health>(target_entity)
            .is_none_or(|h| h.dead)
    {
        return;
    }

    let (
        Some(&attacker_net_id),
        Some(&attacker_pos),
        Some(&attacker_rot),
        Some(&attacker_bbox),
        Some(&attacker_move),
        Some(&attacker_combat),
        Some(attacker_inv),
    ) = (
        level.get::<NetworkEntityId>(attacker_entity),
        level.get::<Position>(attacker_entity),
        level.get::<Rotation>(attacker_entity),
        level.get::<BoundingBox>(attacker_entity),
        level.get::<MovementState>(attacker_entity),
        level.get::<CombatState>(attacker_entity),
        level.get::<PlayerInventory>(attacker_entity),
    )
    else {
        return;
    };
    let (Some(&target_pos), Some(&target_bbox)) = (
        level.get::<Position>(target_entity),
        level.get::<BoundingBox>(target_entity),
    ) else {
        return;
    };

    // 1. Distance check: eye-to-target AABB <= 6.0 blocks.
    let eye = player_eye_position(attacker_pos);
    let target_aabb = target_bbox.aabb_at(target_pos);
    let dist_sq: f64 = (0..3)
        .map(|i| {
            let c = eye[i].clamp(target_aabb.min[i], target_aabb.max[i]);
            (eye[i] - c).powi(2)
        })
        .sum();
    if dist_sq > MAX_MELEE_REACH * MAX_MELEE_REACH {
        return;
    }

    // 2. Line-of-sight check (feet/center/eye probe points so slabs/fences don't false-reject,
    //    while solid walls reliably block attacks).
    let has_los = [0.2, 0.9, 1.62].into_iter().any(|y_off| {
        terrain.has_line_of_sight(eye, [target_pos.0[0], target_pos.0[1] + y_off, target_pos.0[2]])
    });
    if !has_los {
        return;
    }

    let attacker_name = attacker_profile.name.clone();
    let attacker_survival = attacker_profile.is_survival();
    let weapon = attacker_inv.hand(Hand::Main);
    let stats = weapon_stats(weapon.map(|s| s.item));
    let ticks_since = tick.saturating_sub(attacker_combat.last_attack_tick);
    let scale = attack_strength_scale(ticks_since, stats.attack_speed);
    let full_strength = scale > 0.9;
    let sprint_knockback = attacker_move.sprinting && full_strength;
    let attacker_in_water = terrain
        .query_fluid(attacker_bbox.aabb_at(attacker_pos))
        .in_water;
    let critical = full_strength
        && attacker_move.fall_distance > 0.0
        && !attacker_move.on_ground
        && !attacker_move.sprinting
        && !attacker_in_water;
    let mut base_damage = scale_attack_damage(stats.attack_damage, scale);
    if critical {
        base_damage *= 1.5;
    }

    // Reset attacker cooldown immediately (even if target was invulnerable/Creative).
    if let Some(mut combat) = level.get_mut::<CombatState>(attacker_entity) {
        combat.last_attack_tick = tick;
    }

    let cause = DamageCause::Melee {
        attacker: attacker_uuid,
        attacker_entity_id: attacker_net_id.0,
        attacker_name,
        critical,
        sprint_knockback,
        source_pos: attacker_pos.0,
        attacker_yaw: attacker_rot.yaw,
    };

    let outcome = level.hurt(target_entity, base_damage, &cause);

    if outcome.applied {
        // Post-attack attacker side effects: exhaustion, weapon durability & break sound, sprint interrupt.
        let mut weapon_broke = false;
        if attacker_survival {
            if let Some(mut hunger) = level.get_mut::<Hunger>(attacker_entity) {
                add_exhaustion(&mut hunger, true, false, 0.1);
            }
            if stats.durability_cost > 0 {
                let mut changed = false;
                if let Some(mut inv) = level.get_mut::<PlayerInventory>(attacker_entity) {
                    let had_weapon = inv.hand(Hand::Main).is_some();
                    if inv.damage_hand(Hand::Main, stats.durability_cost)
                        == crate::game::ClickResult::Changed
                    {
                        changed = true;
                        weapon_broke = had_weapon && inv.hand(Hand::Main).is_none();
                    }
                }
                if changed {
                    level.resource_mut::<DirtyInventories>().mark(attacker_uuid);
                }
            }
        }
        if weapon_broke {
            level.play_sound(
                "minecraft:entity.item.break",
                SoundSource::Players,
                attacker_pos.0,
                0.8,
                0.9,
            );
        }
        if sprint_knockback {
            if let Some(mut mv) = level.get_mut::<MovementState>(attacker_entity) {
                mv.sprinting = false;
            }
            level.play_sound(
                "minecraft:entity.player.attack.knockback",
                SoundSource::Players,
                attacker_pos.0,
                1.0,
                1.0,
            );
        }
        if critical {
            level.play_sound(
                "minecraft:entity.player.attack.crit",
                SoundSource::Players,
                attacker_pos.0,
                1.0,
                1.0,
            );
            if let Some(target_net_id) = level.get::<NetworkEntityId>(target_entity).map(|id| id.0)
            {
                let crit_pkt = EntityAnimation {
                    id: target_net_id,
                    animation: 1, // critical hit particle burst
                };
                if level.get::<PlayerProfile>(target_entity).is_some() {
                    if let Some(target_uuid) = level.get::<EntityUuid>(target_entity).map(|u| u.0) {
                        level
                            .resource_mut::<OutputQueue>()
                            .broadcast_viewers(target_uuid, true, crit_pkt);
                    }
                } else {
                    level
                        .resource_mut::<OutputQueue>()
                        .push(GameOutput::WorldEntity(WorldEntitySync::Event {
                            entity_id: target_net_id,
                            packet: Box::new(crit_pkt.into()),
                        }));
                }
            }
        } else {
            level.play_sound(
                if full_strength {
                    "minecraft:entity.player.attack.strong"
                } else {
                    "minecraft:entity.player.attack.weak"
                },
                SoundSource::Players,
                target_pos.0,
                1.0,
                1.0,
            );
        }
    } else {
        level.play_sound(
            "minecraft:entity.player.attack.nodamage",
            SoundSource::Players,
            attacker_pos.0,
            1.0,
            1.0,
        );
    }
}

/// Handle `ServerboundInteractPacket` (right-click on an entity).
/// Currently syncs secondary-action sneak flag; extensible for future mob
/// feeding/shearing/trading interactions.
pub(crate) fn apply_interact_entity(
    world: &mut World,
    actor_uuid: Uuid,
    target_entity_id: i32,
    _hand: i32,
    _location: [f64; 3],
    sneaking: bool,
) {
    let (actor_entity, target_entity) = {
        let reg = world.resource::<EntityRegistry>();
        let Some(&actor) = reg.players.get(&actor_uuid) else {
            return;
        };
        let Some(&target) = reg.by_net_id.get(&target_entity_id) else {
            return;
        };
        (actor, target)
    };
    if actor_entity == target_entity {
        return;
    }
    if let Some(mut mv) = world.get_mut::<MovementState>(actor_entity) {
        mv.sneaking = sneaking;
    }
}
