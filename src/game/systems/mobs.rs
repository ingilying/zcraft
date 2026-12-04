//! Authoritative 20 TPS living mob spawning, AI, physics, hazards, and AOI sync.
use crate::{
    game::{
        AIR_STATE, BEDROCK_STATE, DamageCause, GRASS_BLOCK_STATE, MobCategory, MobKind,
        components::{
            BoundingBox, EntityUuid, EnvironmentState, Health, MobAiState, MobMarker, MobSyncState,
            MobType, NetworkEntityId, PhysicsBody, PlayerMarker, PlayerProfile, Position, Rotation,
            Velocity, player_eye_position,
        },
        events::DamageMsg,
        io::{GameOutput, WorldEntitySync},
        resources::{EntityRegistry, LoadedEntityChunks, OutputQueue, TickClock, VoxelWorld},
    },
    protocol::packets::{play::SoundSource, play_entities::SwingAnimation},
    world::{self, BlockPos, DAY_LENGTH},
};
use bevy_ecs::{
    prelude::{Commands, Entity, MessageWriter, Query, Res, ResMut, With, Without, World},
    query::{QueryData, QueryFilter},
};
use rand::Rng;
use uuid::Uuid;

/// Upper bound on active living mobs in memory to prevent runaway `/summon` spam.
pub const MAX_MOBS: usize = 256;

/// Vanilla-aligned per-category natural spawning caps.
pub const HOSTILE_MOB_CAP: usize = 70;
pub const PASSIVE_MOB_CAP: usize = 10;

/// Vanilla safe radius around every player where natural spawning is forbidden.
pub const SPAWN_MIN_DIST: f64 = 24.0;
/// Maximum horizontal distance from a player for natural spawn attempts.
pub const SPAWN_MAX_DIST: f64 = 96.0;
/// Vanilla instant-despawn radius for hostile mobs (128 blocks).
pub const INSTANT_DESPAWN_DIST: f64 = 128.0;
/// Vanilla random-despawn minimum radius for hostile mobs (32 blocks, 1/800 per tick).
pub const RANDOM_DESPAWN_DIST: f64 = 32.0;

/// Vanilla living-entity death animation duration before entity removal (20 ticks = 1.0s).
pub const MOB_DEATH_TICKS: u16 = 20;

/// Vanilla horizontal melee attack reach for zombies.
const ZOMBIE_ATTACK_RANGE: f64 = 1.8;

#[derive(QueryFilter)]
pub(crate) struct MobNotPlayer {
    _mob: With<MobMarker>,
    _not_player: Without<PlayerMarker>,
}

#[derive(QueryFilter)]
pub(crate) struct PlayerNotMob {
    _player: With<PlayerMarker>,
    _not_mob: Without<MobMarker>,
}

#[derive(QueryData)]
pub(crate) struct TargetablePlayer {
    entity: Entity,
    uuid: &'static EntityUuid,
    profile: &'static PlayerProfile,
    health: &'static Health,
    pos: &'static Position,
}

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct TickMob {
    entity: Entity,
    net_id: &'static NetworkEntityId,
    kind: &'static MobType,
    pos: &'static mut Position,
    rot: &'static mut Rotation,
    vel: &'static mut Velocity,
    bbox: &'static BoundingBox,
    body: &'static mut PhysicsBody,
    health: &'static Health,
    env: &'static mut EnvironmentState,
    ai: &'static mut MobAiState,
}

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct SyncMob {
    net_id: &'static NetworkEntityId,
    pos: &'static Position,
    rot: &'static Rotation,
    vel: &'static Velocity,
    body: &'static PhysicsBody,
    health: &'static Health,
    env: &'static EnvironmentState,
    sync: &'static mut MobSyncState,
}

#[derive(Clone, Copy)]
struct TargetPlayer {
    uuid: Uuid,
    entity: Entity,
    pos: Position,
}

/// Immediately spawn a living mob entity into the ECS `World`, register its
/// `NetworkEntityId` in `EntityRegistry`, and emit `WorldEntitySync::SpawnMob`.
pub(crate) fn spawn_mob(
    world: &mut World,
    kind: MobKind,
    position: [f64; 3],
    yaw: f32,
) -> Option<(Entity, i32)> {
    let active_mobs = world
        .query_filtered::<Entity, With<MobMarker>>()
        .iter(world)
        .count();
    if active_mobs >= MAX_MOBS {
        return None;
    }

    let net_id = world.resource::<EntityRegistry>().allocate_entity_id()?;
    let uuid = Uuid::from_u128(rand::random());
    let stats = kind.stats();
    let mut rng = rand::thread_rng();
    let entity = world
        .spawn((
            MobMarker,
            MobType(kind),
            NetworkEntityId(net_id),
            EntityUuid(uuid),
            Position(position),
            Rotation { yaw, pitch: 0.0 },
            Velocity([0.0; 3]),
            BoundingBox::new(stats.half_width, stats.height),
            PhysicsBody::living(),
            Health {
                current: stats.max_health,
                dead: false,
                last_hurt_tick: None,
                last_hurt_amount: 0.0,
            },
            EnvironmentState::default(),
            MobAiState {
                wander_cooldown: rng.gen_range(20..80),
                ambient_cooldown: rng.gen_range(80..200),
                ..Default::default()
            },
            MobSyncState {
                last_synced_pos: position,
                last_synced_yaw: yaw,
                last_synced_pitch: 0.0,
                last_on_ground: true,
                last_on_fire: false,
                last_health: stats.max_health,
                ticks_since_sync: 0,
            },
        ))
        .id();

    world
        .resource_mut::<EntityRegistry>()
        .by_net_id
        .insert(net_id, entity);
    world
        .resource_mut::<OutputQueue>()
        .push(GameOutput::WorldEntity(WorldEntitySync::SpawnMob {
            id: net_id,
            uuid,
            entity_type: kind.protocol_type_id(),
            tracking_range_chunks: stats.tracking_range_chunks,
            position,
            yaw,
            pitch: 0.0,
            velocity: [0.0; 3],
            health: stats.max_health,
        }));
    Some((entity, net_id))
}

/// Restore a persisted living mob from Anvil `entities/r.<rx>.<rz>.mca` into the ECS `World`.
pub(crate) fn restore_mob(world: &mut World, saved: world::SavedMob) -> Option<(Entity, i32)> {
    let active_mobs = world
        .query_filtered::<Entity, With<MobMarker>>()
        .iter(world)
        .count();
    if active_mobs >= MAX_MOBS {
        return None;
    }

    let net_id = world.resource::<EntityRegistry>().allocate_entity_id()?;
    let stats = saved.kind.stats();
    let health = saved.health.clamp(0.01, stats.max_health);
    let mut rng = rand::thread_rng();
    let mut body = PhysicsBody::living();
    body.on_ground = saved.on_ground;

    let entity = world
        .spawn((
            MobMarker,
            MobType(saved.kind),
            NetworkEntityId(net_id),
            EntityUuid(saved.uuid),
            Position(saved.position),
            Rotation {
                yaw: saved.yaw,
                pitch: saved.pitch,
            },
            Velocity(saved.velocity),
            BoundingBox::new(stats.half_width, stats.height),
            body,
            Health {
                current: health,
                dead: false,
                last_hurt_tick: None,
                last_hurt_amount: 0.0,
            },
            EnvironmentState {
                fire_ticks: saved.fire_ticks,
                ..Default::default()
            },
            MobAiState {
                wander_cooldown: rng.gen_range(20..80),
                ambient_cooldown: rng.gen_range(80..200),
                fall_distance: saved.fall_distance,
                ..Default::default()
            },
            MobSyncState {
                last_synced_pos: saved.position,
                last_synced_yaw: saved.yaw,
                last_synced_pitch: saved.pitch,
                last_on_ground: saved.on_ground,
                last_on_fire: saved.fire_ticks > 0,
                last_health: health,
                ticks_since_sync: 0,
            },
        ))
        .id();

    world
        .resource_mut::<EntityRegistry>()
        .by_net_id
        .insert(net_id, entity);
    let mut out = world.resource_mut::<OutputQueue>();
    out.push(GameOutput::WorldEntity(WorldEntitySync::SpawnMob {
        id: net_id,
        uuid: saved.uuid,
        entity_type: saved.kind.protocol_type_id(),
        tracking_range_chunks: stats.tracking_range_chunks,
        position: saved.position,
        yaw: saved.yaw,
        pitch: saved.pitch,
        velocity: saved.velocity,
        health,
    }));
    if saved.fire_ticks > 0 {
        out.push(GameOutput::WorldEntity(WorldEntitySync::PatchMobMeta {
            id: net_id,
            on_fire: true,
            health,
        }));
    }
    Some((entity, net_id))
}

#[derive(QueryData)]
pub(crate) struct SnapshotMob {
    kind: &'static MobType,
    uuid: &'static EntityUuid,
    pos: &'static Position,
    rot: &'static Rotation,
    vel: &'static Velocity,
    body: &'static PhysicsBody,
    health: &'static Health,
    env: &'static EnvironmentState,
    ai: &'static MobAiState,
}

/// Export snapshots of all living mobs for Anvil `entities/r.<rx>.<rz>.mca` persistence.
pub(crate) fn snapshot_mobs(world: &mut World) -> Vec<world::SavedMob> {
    let mut query = world.query_filtered::<SnapshotMob, With<MobMarker>>();
    query
        .iter(world)
        .filter(|m| !m.health.dead && m.health.current > 0.0)
        .map(|m| world::SavedMob {
            kind: m.kind.0,
            uuid: m.uuid.0,
            position: m.pos.0,
            velocity: m.vel.0,
            yaw: m.rot.yaw,
            pitch: m.rot.pitch,
            health: m.health.current,
            fire_ticks: m.env.fire_ticks,
            on_ground: m.body.on_ground,
            fall_distance: m.ai.fall_distance,
        })
        .collect()
}

/// Export snapshots grouped by chunk for `/save-all` and shutdown: includes every
/// currently active entity chunk (even if empty, so cleared chunks wipe their `.mca`
/// slot) plus any chunk containing a live mob, without touching unloaded chunks on disk.
pub(crate) fn active_chunk_mob_snapshots(world: &mut World) -> Vec<([i32; 2], Vec<world::SavedMob>)> {
    let mut by_chunk: std::collections::BTreeMap<[i32; 2], Vec<world::SavedMob>> =
        std::collections::BTreeMap::new();
    for chunk in world.resource::<LoadedEntityChunks>().active_chunks() {
        by_chunk.entry(chunk).or_default();
    }
    for mob in snapshot_mobs(world) {
        let chunk = world::chunk_at(mob.position[0], mob.position[2]);
        by_chunk.entry(chunk).or_default().push(mob);
    }
    by_chunk.into_iter().collect()
}

/// Restore asynchronously loaded mobs for a newly-active chunk, ignoring stale
/// loads if the chunk was already unloaded before disk I/O completed.
pub(crate) fn apply_chunk_entities_loaded(
    world: &mut World,
    chunk: [i32; 2],
    mobs: Vec<world::SavedMob>,
) {
    if !world
        .resource_mut::<LoadedEntityChunks>()
        .mark_loaded(chunk)
    {
        return;
    }
    if mobs.is_empty() {
        return;
    }
    let existing: std::collections::HashSet<Uuid> = world
        .query_filtered::<&EntityUuid, With<MobMarker>>()
        .iter(world)
        .map(|u| u.0)
        .collect();
    for saved in mobs {
        if !existing.contains(&saved.uuid) {
            let _ = restore_mob(world, saved);
        }
    }
}

/// Unload all mobs residing in `chunks` (which just transitioned to 0 watchers),
/// despawning them from ECS and emitting `GameOutput::PersistChunkEntities` when
/// disk persistence is enabled.
pub(crate) fn unload_entity_chunks(world: &mut World, chunks: &[[i32; 2]]) {
    if chunks.is_empty() {
        return;
    }
    let chunk_set: std::collections::HashSet<[i32; 2]> = chunks.iter().copied().collect();
    let mut by_chunk: std::collections::BTreeMap<[i32; 2], Vec<world::SavedMob>> =
        chunks.iter().map(|&c| (c, Vec::new())).collect();
    let mut to_despawn: Vec<(Entity, i32)> = Vec::new();

    {
        let mut query = world.query_filtered::<(Entity, &NetworkEntityId, SnapshotMob), With<MobMarker>>();
        for (entity, net_id, m) in query.iter(world) {
            let chunk = world::chunk_at(m.pos.0[0], m.pos.0[2]);
            if !chunk_set.contains(&chunk) {
                continue;
            }
            to_despawn.push((entity, net_id.0));
            if !m.health.dead && m.health.current > 0.0 {
                by_chunk.entry(chunk).or_default().push(world::SavedMob {
                    kind: m.kind.0,
                    uuid: m.uuid.0,
                    position: m.pos.0,
                    velocity: m.vel.0,
                    yaw: m.rot.yaw,
                    pitch: m.rot.pitch,
                    health: m.health.current,
                    fire_ticks: m.env.fire_ticks,
                    on_ground: m.body.on_ground,
                    fall_distance: m.ai.fall_distance,
                });
            }
        }
    }

    if !to_despawn.is_empty() {
        let mut removed_ids = Vec::with_capacity(to_despawn.len());
        for (entity, net_id) in to_despawn {
            let _ = world.despawn(entity);
            let mut reg = world.resource_mut::<EntityRegistry>();
            reg.by_net_id.remove(&net_id);
            reg.release_entity_id(net_id);
            removed_ids.push(net_id);
        }
        world
            .resource_mut::<OutputQueue>()
            .push(GameOutput::WorldEntity(WorldEntitySync::Remove(removed_ids)));
    }

    if world.resource::<VoxelWorld>().0.has_storage() {
        let mut out = world.resource_mut::<OutputQueue>();
        for (chunk, mobs) in by_chunk {
            out.push(GameOutput::PersistChunkEntities { chunk, mobs });
        }
    }
}

/// Convert a horizontal delta `(dx, dz)` to Minecraft yaw degrees (`+Z = 0`, `-X = +90`).
fn yaw_from_delta(dx: f64, dz: f64) -> f32 {
    ((-dx).atan2(dz).to_degrees()) as f32
}

/// Convert a 3D delta `(dx, dy, dz)` to Minecraft pitch degrees.
fn pitch_from_delta(dx: f64, dy: f64, dz: f64) -> f32 {
    let horiz = (dx * dx + dz * dz).sqrt();
    if horiz < 1e-6 {
        return 0.0;
    }
    (-(dy.atan2(horiz).to_degrees()) as f32).clamp(-90.0, 90.0)
}

/// Check whether the sky directly above `head_pos` is unobstructed by solid/opaque blocks.
fn has_open_sky(terrain: &world::World, head_pos: [f64; 3]) -> bool {
    let bx = head_pos[0].floor() as i32;
    let bz = head_pos[2].floor() as i32;
    let start_y = (head_pos[1].floor() as i32 + 1).max(world::MIN_Y);
    let max_y = world::MIN_Y + world::HEIGHT - 1;
    for y in start_y..=max_y {
        match terrain.block_at_if_loaded(BlockPos([bx, y, bz])) {
            Some(AIR_STATE) => continue,
            Some(_) => return false,
            None => return false,
        }
    }
    true
}

/// 20 TPS living mob simulation: death countdown, AI (wander / panic / chase + melee),
/// rigid-body AABB physics with obstacle jumping, fall damage, and environmental hazards.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tick_mobs_system(
    clock: Res<TickClock>,
    world: Res<VoxelWorld>,
    mut registry: ResMut<EntityRegistry>,
    mut mobs: Query<TickMob, MobNotPlayer>,
    players: Query<TargetablePlayer, PlayerNotMob>,
    mut commands: Commands,
    mut damage: MessageWriter<DamageMsg>,
    mut out: ResMut<OutputQueue>,
) {
    let living_players: Vec<TargetPlayer> = players
        .iter()
        .filter(|p| p.profile.is_survival() && !p.health.dead)
        .map(|p| TargetPlayer {
            uuid: p.uuid.0,
            entity: p.entity,
            pos: *p.pos,
        })
        .collect();

    let time = world.0.time();
    let weather = world.0.weather();
    let is_daylight = time.day_time.rem_euclid(DAY_LENGTH) < 12_000 && !weather.raining;
    let mut rng = rand::thread_rng();
    let mut removed_ids = Vec::new();

    for mut mob in &mut mobs {
        // 1. Dead mob: wait out the 20-tick client tip-over animation, then despawn.
        if mob.health.dead {
            if mob.ai.death_ticks == 0 {
                commands.entity(mob.entity).despawn();
                registry.by_net_id.remove(&mob.net_id.0);
                registry.release_entity_id(mob.net_id.0);
                removed_ids.push(mob.net_id.0);
            } else {
                mob.ai.death_ticks -= 1;
            }
            continue;
        }

        let kind = mob.kind.0;
        let stats = kind.stats();

        // 2. Tick AI cooldowns.
        mob.ai.attack_cooldown = mob.ai.attack_cooldown.saturating_sub(1);
        mob.ai.panic_ticks = mob.ai.panic_ticks.saturating_sub(1);
        mob.ai.wander_cooldown = mob.ai.wander_cooldown.saturating_sub(1);
        if mob.ai.ambient_cooldown == 0 {
            mob.ai.ambient_cooldown = rng.gen_range(160..320);
            let source = match kind.category() {
                MobCategory::Passive => SoundSource::Neutral,
                MobCategory::Hostile => SoundSource::Hostile,
            };
            out.play_sound(stats.ambient_sound, source, mob.pos.0, 0.8, 1.0);
        } else {
            mob.ai.ambient_cooldown -= 1;
        }

        // 3. Decide desired horizontal movement `[vx, vz]` and rotation.
        let mut desired_move: Option<[f64; 2]> = None;

        match kind.category() {
            MobCategory::Hostile => {
                // Keep or acquire nearest living Survival player within follow_range.
                let range_sq = stats.follow_range * stats.follow_range;
                let mob_eye = [
                    mob.pos.0[0],
                    mob.pos.0[1] + stats.height * 0.85,
                    mob.pos.0[2],
                ];
                let mut best: Option<(TargetPlayer, f64)> = None;
                for &p in &living_players {
                    let dx = p.pos.0[0] - mob.pos.0[0];
                    let dy = p.pos.0[1] - mob.pos.0[1];
                    let dz = p.pos.0[2] - mob.pos.0[2];
                    let d2 = dx * dx + dy * dy + dz * dz;
                    if d2 <= range_sq
                        && best.is_none_or(|(_, best_d2)| d2 < best_d2)
                        && (d2 <= 144.0
                            || world
                                .0
                                .has_line_of_sight(mob_eye, player_eye_position(p.pos)))
                    {
                        best = Some((p, d2));
                    }
                }

                if let Some((target, _)) = best {
                    mob.ai.target_player = Some(target.uuid);
                    mob.ai.wander_target = None;
                    let dx = target.pos.0[0] - mob.pos.0[0];
                    let dy = (target.pos.0[1] + 1.4) - mob_eye[1];
                    let dz = target.pos.0[2] - mob.pos.0[2];
                    let horiz_sq = dx * dx + dz * dz;
                    mob.rot.yaw = yaw_from_delta(dx, dz);
                    mob.rot.pitch = pitch_from_delta(dx, dy, dz);

                    if horiz_sq > 0.64 {
                        let inv = 1.0 / horiz_sq.sqrt();
                        desired_move = Some([dx * inv * stats.move_speed, dz * inv * stats.move_speed]);
                    }

                    // Melee attack when within reach and off cooldown.
                    let vert_dist = (target.pos.0[1] - mob.pos.0[1]).abs();
                    if horiz_sq <= ZOMBIE_ATTACK_RANGE * ZOMBIE_ATTACK_RANGE
                        && vert_dist <= 1.5
                        && mob.ai.attack_cooldown == 0
                    {
                        mob.ai.attack_cooldown = 20;
                        damage.write(DamageMsg {
                            target: target.entity,
                            amount: stats.attack_damage,
                            cause: DamageCause::MobAttack {
                                attacker_entity_id: mob.net_id.0,
                                attacker_name: kind.display_name().to_string(),
                                source_pos: mob.pos.0,
                            },
                        });
                        out.push(GameOutput::WorldEntity(WorldEntitySync::Event {
                            entity_id: mob.net_id.0,
                            packet: Box::new(
                                SwingAnimation {
                                    id: mob.net_id.0,
                                    hand: 0,
                                }
                                .into(),
                            ),
                        }));
                    }
                } else {
                    mob.ai.target_player = None;
                }
            }
            MobCategory::Passive => {
                if mob.ai.panic_ticks > 0 {
                    mob.ai.wander_target = None;
                    let [dx, dz] = mob.ai.panic_dir;
                    let speed = stats.move_speed * 1.5;
                    mob.rot.yaw = yaw_from_delta(dx, dz);
                    mob.rot.pitch = 0.0;
                    desired_move = Some([dx * speed, dz * speed]);
                }
            }
        }

        // Fallback idle / random wander when neither chasing nor panicking.
        if desired_move.is_none() && mob.ai.target_player.is_none() && mob.ai.panic_ticks == 0 {
            if let Some([tx, tz]) = mob.ai.wander_target {
                let dx = tx - mob.pos.0[0];
                let dz = tz - mob.pos.0[2];
                let dist_sq = dx * dx + dz * dz;
                if dist_sq <= 0.36 || mob.ai.wander_cooldown == 0 {
                    mob.ai.wander_target = None;
                    mob.ai.wander_cooldown = rng.gen_range(40..120);
                } else {
                    let inv = 1.0 / dist_sq.sqrt();
                    let speed = stats.move_speed * 0.75;
                    mob.rot.yaw = yaw_from_delta(dx, dz);
                    mob.rot.pitch = 0.0;
                    desired_move = Some([dx * inv * speed, dz * inv * speed]);
                }
            } else if mob.ai.wander_cooldown == 0 {
                let ox = rng.gen_range(-8.0..=8.0);
                let oz = rng.gen_range(-8.0..=8.0);
                mob.ai.wander_target = Some([mob.pos.0[0] + ox, mob.pos.0[2] + oz]);
                mob.ai.wander_cooldown = rng.gen_range(60..140);
            }
        }

        // 4. Rigid-body AABB physics (skip if chunk is not loaded in memory).
        let feet_block = BlockPos([
            mob.pos.0[0].floor() as i32,
            mob.pos.0[1].floor() as i32,
            mob.pos.0[2].floor() as i32,
        ]);
        if feet_block.valid() && world.0.block_at_if_loaded(feet_block).is_none() {
            continue;
        }

        let aabb = mob.bbox.aabb_at(*mob.pos);
        let fluid = world.0.query_fluid(aabb);
        mob.body.in_water = fluid.in_water;
        mob.body.in_lava = fluid.in_lava;
        let flow = fluid.current_impulse(mob.vel.0, false);

        // Apply AI horizontal steering smoothly so melee knockback is preserved.
        let recently_hurt = mob
            .health
            .last_hurt_tick
            .is_some_and(|t| clock.tick.saturating_sub(t) < 6);
        if !recently_hurt && let Some([mx, mz]) = desired_move {
            let accel = if mob.body.on_ground { 0.6 } else { 0.25 };
            mob.vel.0[0] += (mx - mob.vel.0[0]) * accel;
            mob.vel.0[2] += (mz - mob.vel.0[2]) * accel;
        }

        // Vertical gravity / swimming buoyancy.
        if fluid.in_water {
            mob.vel.0[0] = mob.vel.0[0] * 0.8 + flow[0];
            mob.vel.0[2] = mob.vel.0[2] * 0.8 + flow[2];
            if desired_move.is_some() || fluid.water_height > 0.4 {
                mob.vel.0[1] = (mob.vel.0[1] + 0.04).min(0.15);
            } else {
                mob.vel.0[1] = (mob.vel.0[1] - 0.02).max(-0.2);
            }
        } else if fluid.in_lava {
            mob.vel.0[0] = mob.vel.0[0] * 0.5 + flow[0];
            mob.vel.0[2] = mob.vel.0[2] * 0.5 + flow[2];
            mob.vel.0[1] = (mob.vel.0[1] - 0.02).max(-0.2);
        } else {
            mob.vel.0[1] = (mob.vel.0[1] - mob.body.gravity).max(-3.92);
        }

        let sweep =
            world
                .0
                .sweep_aabb(aabb, mob.vel.0, mob.body.step_height, mob.body.on_ground);
        mob.pos.0[0] += sweep.delta[0];
        mob.pos.0[1] += sweep.delta[1];
        mob.pos.0[2] += sweep.delta[2];
        mob.body.on_ground = sweep.on_ground;

        // Track fall distance and apply fall damage on landing.
        if mob.body.in_water {
            mob.ai.fall_distance = 0.0;
        } else if sweep.delta[1] < 0.0 {
            mob.ai.fall_distance += -sweep.delta[1];
        }
        if sweep.on_ground {
            if mob.ai.fall_distance > 3.0 {
                let fall_dmg = (mob.ai.fall_distance - 3.0).floor() as f32;
                if fall_dmg > 0.0 {
                    damage.write(DamageMsg {
                        target: mob.entity,
                        amount: fall_dmg,
                        cause: DamageCause::Fall,
                    });
                }
            }
            mob.ai.fall_distance = 0.0;
        }

        // Jump over 1-block horizontal obstacles when actively trying to move.
        if (sweep.collided_x || sweep.collided_z) && sweep.on_ground && desired_move.is_some() {
            mob.vel.0[1] = 0.42;
            mob.body.on_ground = false;
        }

        if sweep.collided_x {
            mob.vel.0[0] = 0.0;
        }
        if sweep.collided_z {
            mob.vel.0[2] = 0.0;
        }
        let horiz_drag = if sweep.on_ground {
            mob.body.air_drag * mob.body.ground_friction
        } else {
            mob.body.air_drag
        };
        mob.vel.0[0] *= horiz_drag;
        mob.vel.0[2] *= horiz_drag;
        if sweep.collided_y {
            mob.vel.0[1] = 0.0;
        } else {
            mob.vel.0[1] *= mob.body.air_drag;
        }

        // 5. Environmental hazards (void, water extinguish, lava, fire, daylight burning).
        if mob.pos.0[1] < f64::from(world::MIN_Y) - 64.0 {
            damage.write(DamageMsg {
                target: mob.entity,
                amount: 4.0,
                cause: DamageCause::OutOfWorld,
            });
            continue;
        }

        if mob.body.in_water {
            mob.env.fire_ticks = 0;
        }
        if mob.body.in_lava {
            mob.env.fire_ticks = mob.env.fire_ticks.max(300);
            damage.write(DamageMsg {
                target: mob.entity,
                amount: 4.0,
                cause: DamageCause::Lava,
            });
        } else if let Some(state) = world.0.block_at_if_loaded(feet_block)
            && let Some((_, bdef, _)) = crate::game::registry().state_by_id(state)
            && matches!(bdef.name.as_str(), "minecraft:fire" | "minecraft:soul_fire")
        {
            mob.env.fire_ticks = mob.env.fire_ticks.max(160);
            damage.write(DamageMsg {
                target: mob.entity,
                amount: 1.0,
                cause: DamageCause::InFire,
            });
        }

        // Undead daylight burning (vanilla `Zombie.isSunSensitive`).
        if stats.burns_in_daylight
            && is_daylight
            && !mob.body.in_water
            && mob.env.fire_ticks < 20
            && clock.tick.is_multiple_of(10)
            && has_open_sky(&world.0, [mob.pos.0[0], mob.pos.0[1] + stats.height, mob.pos.0[2]])
        {
            mob.env.fire_ticks = 160;
        }

        if mob.env.fire_ticks > 0 {
            mob.env.fire_ticks -= 1;
            if mob.env.fire_ticks % 20 == 0 {
                damage.write(DamageMsg {
                    target: mob.entity,
                    amount: 1.0,
                    cause: DamageCause::OnFire,
                });
            }
        }
    }

    if !removed_ids.is_empty() {
        out.push(GameOutput::WorldEntity(WorldEntitySync::Remove(removed_ids)));
    }
}

/// Find a valid standing surface Y (`floor` is solid non-bedrock, `y+1` and `y+2` are air)
/// within `min_y..=max_y` of a loaded chunk column `(bx, bz)`.
fn find_spawn_y(
    terrain: &world::World,
    bx: i32,
    bz: i32,
    min_y: i32,
    max_y: i32,
    require_grass: bool,
) -> Option<i32> {
    let lo = min_y.max(world::MIN_Y + 1);
    let hi = max_y.min(world::MIN_Y + world::HEIGHT - 3);
    for y in (lo..=hi).rev() {
        let floor = terrain.block_at_if_loaded(BlockPos([bx, y, bz]))?;
        if floor == AIR_STATE || floor == BEDROCK_STATE {
            continue;
        }
        if require_grass && floor != GRASS_BLOCK_STATE {
            continue;
        }
        if !crate::game::is_solid_support(floor) {
            continue;
        }
        let above1 = terrain.block_at_if_loaded(BlockPos([bx, y + 1, bz]))?;
        let above2 = terrain.block_at_if_loaded(BlockPos([bx, y + 2, bz]))?;
        if above1 == AIR_STATE && above2 == AIR_STATE {
            return Some(y + 1);
        }
    }
    None
}

/// Perform one natural mob spawn attempt for `category` around a random online player,
/// enforcing `SPAWN_MIN_DIST`, category caps, and surface/lighting rules.
/// Returns the number of mobs spawned.
pub(crate) fn try_natural_spawn_attempt(world: &mut World, category: MobCategory) -> usize {
    let players: Vec<[f64; 3]> = world
        .query_filtered::<(&PlayerProfile, &Position), With<PlayerMarker>>()
        .iter(world)
        .filter(|(profile, _)| profile.can_interact())
        .map(|(_, pos)| pos.0)
        .collect();
    if players.is_empty() {
        return 0;
    }

    let (mut hostile_count, mut passive_count) = (0usize, 0usize);
    for (kind, health) in world
        .query_filtered::<(&MobType, &Health), With<MobMarker>>()
        .iter(world)
    {
        if health.dead {
            continue;
        }
        match kind.0.category() {
            MobCategory::Hostile => hostile_count += 1,
            MobCategory::Passive => passive_count += 1,
        }
    }
    let total = hostile_count + passive_count;
    if total >= MAX_MOBS {
        return 0;
    }
    let remaining_cap = match category {
        MobCategory::Hostile => HOSTILE_MOB_CAP.saturating_sub(hostile_count),
        MobCategory::Passive => PASSIVE_MOB_CAP.saturating_sub(passive_count),
    }
    .min(MAX_MOBS - total);
    if remaining_cap == 0 {
        return 0;
    }

    let terrain = world.resource::<VoxelWorld>().0.clone();
    let day_time = terrain.time().day_time.rem_euclid(DAY_LENGTH);
    let is_night = (13_000..=23_000).contains(&day_time);
    let is_day = day_time < 12_000;
    if category == MobCategory::Passive && !is_day {
        return 0;
    }

    let mut rng = rand::thread_rng();
    let anchor = players[rng.gen_range(0..players.len())];
    let min_d2 = SPAWN_MIN_DIST * SPAWN_MIN_DIST;

    // Try up to 6 random candidate columns in the 24..=96 block annulus.
    for _ in 0..6 {
        let angle = rng.gen_range(0.0..std::f64::consts::TAU);
        let max_r = if category == MobCategory::Passive {
            80.0
        } else {
            SPAWN_MAX_DIST
        };
        let radius = rng.gen_range(SPAWN_MIN_DIST..=max_r);
        let bx = (anchor[0] + angle.cos() * radius).floor() as i32;
        let bz = (anchor[2] + angle.sin() * radius).floor() as i32;

        // Enforce 24-block safe radius from ALL online players.
        let cx = f64::from(bx) + 0.5;
        let cz = f64::from(bz) + 0.5;
        if players.iter().any(|p| {
            let dx = cx - p[0];
            let dz = cz - p[2];
            dx * dx + dz * dz < min_d2
        }) {
            continue;
        }

        let base_y = anchor[1].floor() as i32;
        let Some(spawn_y) = find_spawn_y(
            &terrain,
            bx,
            bz,
            base_y - 24,
            base_y + 24,
            category == MobCategory::Passive,
        ) else {
            continue;
        };

        let pos = [cx, f64::from(spawn_y), cz];
        let open_sky = has_open_sky(&terrain, [cx, f64::from(spawn_y) + 1.5, cz]);
        match category {
            MobCategory::Hostile => {
                // Hostiles spawn at night under open sky or underground/sheltered anytime.
                if open_sky && !is_night {
                    continue;
                }
                let pack = rng.gen_range(1..=2).min(remaining_cap);
                let mut spawned = 0;
                for i in 0..pack {
                    let ox = if i == 0 { 0.0 } else { rng.gen_range(-2.0..=2.0) };
                    let oz = if i == 0 { 0.0 } else { rng.gen_range(-2.0..=2.0) };
                    let p = [pos[0] + ox, pos[1], pos[2] + oz];
                    let yaw = rng.gen_range(0.0..360.0);
                    if spawn_mob(world, MobKind::Zombie, p, yaw).is_some() {
                        spawned += 1;
                    }
                }
                return spawned;
            }
            MobCategory::Passive => {
                if !open_sky {
                    continue;
                }
                const PASSIVES: [MobKind; 3] = [MobKind::Pig, MobKind::Cow, MobKind::Sheep];
                let kind = PASSIVES[rng.gen_range(0..PASSIVES.len())];
                let pack = rng.gen_range(2..=3).min(remaining_cap);
                let mut spawned = 0;
                for i in 0..pack {
                    let ox = if i == 0 { 0.0 } else { rng.gen_range(-2.5..=2.5) };
                    let oz = if i == 0 { 0.0 } else { rng.gen_range(-2.5..=2.5) };
                    let p = [pos[0] + ox, pos[1], pos[2] + oz];
                    let yaw = rng.gen_range(0.0..360.0);
                    if spawn_mob(world, kind, p, yaw).is_some() {
                        spawned += 1;
                    }
                }
                return spawned;
            }
        }
    }
    0
}

/// Periodic 20 TPS natural mob spawning & hostile distance-despawning system.
pub(crate) fn tick_mob_spawning_system(world: &mut World) {
    let tick = world.resource::<TickClock>().tick;
    let player_positions: Vec<[f64; 3]> = world
        .query_filtered::<&Position, With<PlayerMarker>>()
        .iter(world)
        .map(|p| p.0)
        .collect();

    // 1. Hostile distance despawning (>128 blocks instant, 32..=128 blocks 1/800 per tick).
    if !player_positions.is_empty() {
        let instant_d2 = INSTANT_DESPAWN_DIST * INSTANT_DESPAWN_DIST;
        let random_d2 = RANDOM_DESPAWN_DIST * RANDOM_DESPAWN_DIST;
        let mut rng = rand::thread_rng();
        let to_despawn: Vec<(Entity, i32)> = world
            .query_filtered::<(Entity, &NetworkEntityId, &MobType, &Health, &Position), With<MobMarker>>()
            .iter(world)
            .filter_map(|(entity, net_id, kind, health, pos)| {
                if health.dead || kind.0.category() != MobCategory::Hostile {
                    return None;
                }
                let min_d2 = player_positions
                    .iter()
                    .map(|p| {
                        let dx = pos.0[0] - p[0];
                        let dy = pos.0[1] - p[1];
                        let dz = pos.0[2] - p[2];
                        dx * dx + dy * dy + dz * dz
                    })
                    .fold(f64::INFINITY, f64::min);
                if min_d2 > instant_d2
                    || (min_d2 > random_d2 && rng.gen_range(0..800u32) == 0)
                {
                    Some((entity, net_id.0))
                } else {
                    None
                }
            })
            .collect();

        if !to_despawn.is_empty() {
            let mut removed_ids = Vec::with_capacity(to_despawn.len());
            for (entity, net_id) in to_despawn {
                let _ = world.despawn(entity);
                let mut reg = world.resource_mut::<EntityRegistry>();
                reg.by_net_id.remove(&net_id);
                reg.release_entity_id(net_id);
                removed_ids.push(net_id);
            }
            world
                .resource_mut::<OutputQueue>()
                .push(GameOutput::WorldEntity(WorldEntitySync::Remove(removed_ids)));
        }
    }

    // 2. Natural spawning: hostiles every 20 ticks (1s), passives every 400 ticks (20s).
    if tick.is_multiple_of(20) {
        let _ = try_natural_spawn_attempt(world, MobCategory::Hostile);
    }
    if tick.is_multiple_of(400) {
        let _ = try_natural_spawn_attempt(world, MobCategory::Passive);
    }
}

/// Sync mob metadata (fire / health) and throttled movement/rotation updates to chunk AOI.
pub(crate) fn sync_mobs_system(
    mut mobs: Query<SyncMob, With<MobMarker>>,
    mut out: ResMut<OutputQueue>,
) {
    for mut mob in &mut mobs {
        let on_fire = mob.env.fire_ticks > 0;
        if on_fire != mob.sync.last_on_fire
            || (mob.health.current - mob.sync.last_health).abs() > 1e-4
        {
            mob.sync.last_on_fire = on_fire;
            mob.sync.last_health = mob.health.current;
            out.push(GameOutput::WorldEntity(WorldEntitySync::PatchMobMeta {
                id: mob.net_id.0,
                on_fire,
                health: mob.health.current,
            }));
        }

        mob.sync.ticks_since_sync = mob.sync.ticks_since_sync.saturating_add(1);
        let dx = mob.pos.0[0] - mob.sync.last_synced_pos[0];
        let dy = mob.pos.0[1] - mob.sync.last_synced_pos[1];
        let dz = mob.pos.0[2] - mob.sync.last_synced_pos[2];
        let moved_sq = dx * dx + dy * dy + dz * dz;
        let yaw_diff = (mob.rot.yaw - mob.sync.last_synced_yaw).abs();
        let pitch_diff = (mob.rot.pitch - mob.sync.last_synced_pitch).abs();
        let ground_changed = mob.body.on_ground != mob.sync.last_on_ground;

        if moved_sq > 0.01
            || yaw_diff > 2.0
            || pitch_diff > 2.0
            || ground_changed
            || (mob.sync.ticks_since_sync >= 20 && moved_sq > 1e-4)
        {
            mob.sync.last_synced_pos = mob.pos.0;
            mob.sync.last_synced_yaw = mob.rot.yaw;
            mob.sync.last_synced_pitch = mob.rot.pitch;
            mob.sync.last_on_ground = mob.body.on_ground;
            mob.sync.ticks_since_sync = 0;
            out.push(GameOutput::WorldEntity(WorldEntitySync::Move {
                id: mob.net_id.0,
                position: mob.pos.0,
                yaw: mob.rot.yaw,
                pitch: mob.rot.pitch,
                on_ground: mob.body.on_ground,
                velocity: mob.vel.0,
            }));
        }
    }
}
