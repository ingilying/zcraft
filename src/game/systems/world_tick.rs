//! 20 TPS `bevy_ecs` simulation systems: world clock/weather, player eating &
//! food/vitals, furnaces, block/fluid physics, and a 5-stage dropped-item pipeline
//! (age/despawn → physics → pickup → stack merge → throttled network sync).
use crate::{
    game::{
        DamageCause, Hand,
        components::{
            BoundingBox, DropLifecycle, DropSyncState, EntityUuid, EnvironmentState, Experience,
            Health, Hunger, ItemDropMarker, ItemStackComp, MAX_AIR_SUPPLY, MovementState,
            NetworkEntityId, PhysicsBody, PlayerActivity, PlayerContainer, PlayerInventory,
            PlayerMarker, PlayerProfile, PlayerSyncTracker, PlayerViewState, Position, Velocity,
            tick_hunger_and_regen,
        },
        events::DamageMsg,
        io::{ContainerKind, GameOutput, WorldEntitySync},
        resources::{
            ChestViewers, DirtyInventories, EntityRegistry, OutputQueue, TickClock, VoxelWorld,
        },
    },
    protocol::packets::{
        play::{GameEvent, SetExperience, SoundSource, TimeUpdate, UpdateHealth},
        play_blocks::{InventoryContent},
        play_entities::{CollectItem, EntityEquipment, EntityMetadata},
    },
    world::{self, Aabb, BlockPos},
};
use bevy_ecs::{
    prelude::{Commands, Entity, MessageWriter, Query, Res, ResMut, With, Without},
    query::{QueryData, QueryFilter},
};
use rand::Rng;

#[derive(QueryFilter)]
pub(crate) struct PlayerNotDrop {
    _player: With<PlayerMarker>,
    _not_drop: Without<ItemDropMarker>,
}

#[derive(QueryFilter)]
pub(crate) struct ItemDropNotPlayer {
    _drop: With<ItemDropMarker>,
    _not_player: Without<PlayerMarker>,
}

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct EatingPlayer {
    uuid: &'static EntityUuid,
    profile: &'static PlayerProfile,
    pos: &'static Position,
    activity: &'static mut PlayerActivity,
    health: &'static Health,
    hunger: &'static mut Hunger,
    inv: &'static mut PlayerInventory,
}

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct FoodPlayer {
    entity: Entity,
    profile: &'static PlayerProfile,
    health: &'static mut Health,
    hunger: &'static mut Hunger,
}

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct EnvironmentPlayer {
    entity: Entity,
    profile: &'static PlayerProfile,
    pos: &'static Position,
    bbox: &'static BoundingBox,
    movement: &'static MovementState,
    health: &'static Health,
    env: &'static mut EnvironmentState,
    view: &'static PlayerViewState,
}

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct SyncPlayer {
    uuid: &'static EntityUuid,
    net_id: &'static NetworkEntityId,
    profile: &'static PlayerProfile,
    movement: &'static MovementState,
    health: &'static Health,
    hunger: &'static Hunger,
    env: &'static EnvironmentState,
    xp: &'static Experience,
    inv: &'static PlayerInventory,
    sync: &'static mut PlayerSyncTracker,
}

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct PickupDrop {
    entity: Entity,
    net_id: &'static NetworkEntityId,
    pos: &'static Position,
    life: &'static DropLifecycle,
    stack: &'static mut ItemStackComp,
}

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct PickupPlayer {
    uuid: &'static EntityUuid,
    net_id: &'static NetworkEntityId,
    profile: &'static PlayerProfile,
    health: &'static Health,
    pos: &'static Position,
    inv: &'static mut PlayerInventory,
}

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct MergeDrop {
    entity: Entity,
    net_id: &'static NetworkEntityId,
    pos: &'static Position,
    vel: &'static Velocity,
    stack: &'static mut ItemStackComp,
    life: &'static mut DropLifecycle,
}

/// Advance world clock and weather cycle (20 TPS).
pub(crate) fn tick_world_clock_system(world: Res<VoxelWorld>, mut out: ResMut<OutputQueue>) {
    let events = world.0.tick();
    if let Some(time) = events.time_sync {
        out.broadcast_global(TimeUpdate::from(time));
    }
    for weather in events.weather {
        out.broadcast_global(GameEvent::from(weather));
    }
}

/// Advance active item eating for living players currently eating a food item.
pub(crate) fn tick_player_eating_system(
    clock: Res<TickClock>,
    mut eaters: Query<EatingPlayer, With<PlayerMarker>>,
    mut dirty_inventories: ResMut<DirtyInventories>,
    mut out: ResMut<OutputQueue>,
) {
    let tick = clock.tick;
    for mut p in &mut eaters {
        if p.health.dead {
            p.activity.eating = None;
            continue;
        }
        let Some(eating) = p.activity.eating else {
            continue;
        };
        if tick.saturating_sub(eating.start_tick) < u64::from(eating.required_ticks) {
            continue;
        }
        p.activity.eating = None;
        if !p.profile.is_survival() {
            continue;
        }
        let Some(stack) = p.inv.hand(eating.hand) else {
            continue;
        };
        if stack.item != eating.item {
            continue;
        }
        if !crate::game::item_behavior(stack.item).on_finish_use(
            p.profile,
            p.health,
            &mut p.hunger,
            stack,
        ) {
            continue;
        }
        let _ = p.inv.drop_hand(eating.hand, false);
        if let Some(remainder) = crate::game::container_remainder(eating.item) {
            p.inv.give_stack(remainder);
        }

        out.play_sound(
            "minecraft:entity.player.burp",
            SoundSource::Players,
            p.pos.0,
            0.5,
            1.0,
        );
        dirty_inventories.mark(p.uuid.0);
    }
}

/// Advance vanilla `FoodData` (exhaustion, regen, starvation) for living players (20 TPS).
pub(crate) fn tick_player_food_system(
    mut players: Query<FoodPlayer, With<PlayerMarker>>,
    mut damage: MessageWriter<DamageMsg>,
) {
    for mut p in &mut players {
        if p.health.dead || !p.profile.is_survival() {
            continue;
        }
        let prev_health = p.health.current;
        let (_vitals_changed, starved) = tick_hunger_and_regen(&mut p.health, &mut p.hunger);
        if starved {
            // Route starvation through the unified damage pipeline while preserving
            // vanilla Normal-difficulty 1 HP floor.
            p.health.current = prev_health;
            let dmg = (prev_health - 1.0).min(1.0);
            if dmg > 0.0 {
                damage.write(DamageMsg {
                    target: p.entity,
                    amount: dmg,
                    cause: DamageCause::Starve,
                });
            }
        }
    }
}

/// Advance environmental hazards for living Survival players (20 TPS):
/// void, lava ignition + contact damage, fire/soul-fire/lit-campfire contact,
/// water fire-extinguish, burning tick, underwater air depletion + drowning,
/// and solid-block head suffocation (`Entity.isInWall`).
pub(crate) fn tick_environment_system(
    world: Res<VoxelWorld>,
    mut players: Query<EnvironmentPlayer, With<PlayerMarker>>,
    mut damage: MessageWriter<DamageMsg>,
    mut out: ResMut<OutputQueue>,
) {
    let reg = crate::game::registry();
    for mut p in &mut players {
        if !p.profile.is_survival() || p.health.dead || p.view.pending_teleport {
            continue;
        }

        // 1. Out-of-world void check (also handled on movement, repeated here for stationary players).
        if p.pos.0[1] < f64::from(world::MIN_Y) - 64.0 {
            damage.write(DamageMsg {
                target: p.entity,
                amount: 4.0,
                cause: DamageCause::OutOfWorld,
            });
            continue;
        }

        // Skip block/fluid sampling if the player's current chunk is not loaded in memory.
        let feet_pos = BlockPos([
            p.pos.0[0].floor() as i32,
            p.pos.0[1].floor() as i32,
            p.pos.0[2].floor() as i32,
        ]);
        if feet_pos.valid() && world.0.block_at_if_loaded(feet_pos).is_none() {
            continue;
        }

        let aabb = p.bbox.aabb_at(*p.pos);
        let fluid = world.0.query_fluid(aabb);
        let is_raining = world.0.weather().raining;

        // 2. Water or rain (exposed to sky) extinguishes active fire (`Entity.isInWaterOrRain`).
        let exposed_to_rain = is_raining && !fluid.in_lava && {
            let head_y = (aabb.max[1].floor() as i32) + 1;
            let mut sheltered = false;
            for y in head_y..(world::MIN_Y + world::HEIGHT) {
                let Some(st) = world
                    .0
                    .block_at_if_loaded(BlockPos([feet_pos.0[0], y, feet_pos.0[2]]))
                else {
                    break;
                };
                if st != crate::game::AIR_STATE
                    && reg
                        .state_by_id(st)
                        .is_some_and(|(_, _, sdef)| sdef.collision || sdef.light_block > 0)
                {
                    sheltered = true;
                    break;
                }
            }
            !sheltered
        };
        if (fluid.in_water || exposed_to_rain) && p.env.fire_ticks > 0 {
            p.env.fire_ticks = 0;
            out.play_sound(
                "minecraft:entity.generic.extinguish_fire",
                SoundSource::Players,
                p.pos.0,
                0.7,
                1.6,
            );
        }

        // 3. Fire / Soul Fire / Lit Campfire overlap (`Entity.checkInsideBlocks`).
        let inner = aabb.deflate(0.001);
        let min_x = inner.min[0].floor() as i32;
        let max_x = inner.max[0].floor() as i32;
        let min_y = inner.min[1].floor() as i32;
        let max_y = inner.max[1].floor() as i32;
        let min_z = inner.min[2].floor() as i32;
        let max_z = inner.max[2].floor() as i32;
        let mut fire_damage: f32 = 0.0;
        'fire_scan: for y in min_y..=max_y {
            for z in min_z..=max_z {
                for x in min_x..=max_x {
                    let bpos = BlockPos([x, y, z]);
                    let Some(state) = world.0.block_at_if_loaded(bpos) else {
                        continue;
                    };
                    let Some((_, bdef, sdef)) = reg.state_by_id(state) else {
                        continue;
                    };
                    match bdef.name.as_str() {
                        "minecraft:fire" => {
                            fire_damage = fire_damage.max(1.0);
                        }
                        "minecraft:soul_fire" => {
                            fire_damage = fire_damage.max(2.0);
                            break 'fire_scan;
                        }
                        "minecraft:campfire" if sdef.light_emission > 0 => {
                            fire_damage = fire_damage.max(1.0);
                        }
                        "minecraft:soul_campfire" if sdef.light_emission > 0 => {
                            fire_damage = fire_damage.max(2.0);
                            break 'fire_scan;
                        }
                        _ => {}
                    }
                }
            }
        }

        // 4. Periodic burning tick (vanilla `Entity.baseTick`: runs before block-contact ignition,
        //    so standing in fire/lava never emits both `InFire`/`Lava` and `OnFire` on the same tick).
        if p.env.fire_ticks > 0 {
            if !fluid.in_lava && fire_damage == 0.0 && p.env.fire_ticks % 20 == 0 {
                damage.write(DamageMsg {
                    target: p.entity,
                    amount: 1.0,
                    cause: DamageCause::OnFire,
                });
            }
            p.env.fire_ticks -= 1;
        }

        // 5. Lava contact (vanilla `Entity.lavaIgnite`: 15s = 300 ticks, `lavaHurt`: 4.0 dmg).
        if fluid.in_lava {
            p.env.fire_ticks = p.env.fire_ticks.max(300);
            damage.write(DamageMsg {
                target: p.entity,
                amount: 4.0,
                cause: DamageCause::Lava,
            });
        }

        // 6. Fire block contact ignition & damage.
        if fire_damage > 0.0 {
            if !fluid.in_water && !exposed_to_rain {
                p.env.fire_ticks = p.env.fire_ticks.max(160);
            }
            damage.write(DamageMsg {
                target: p.entity,
                amount: fire_damage,
                cause: DamageCause::InFire,
            });
        }

        // 6. Drowning: check eye immersion in water (respects partial fluid heights).
        let eye_y = p.pos.0[1] + if p.movement.sneaking { 1.27 } else { 1.62 };
        let eye_probe = Aabb::new(
            [p.pos.0[0] - 0.01, eye_y - 0.01, p.pos.0[2] - 0.01],
            [p.pos.0[0] + 0.01, eye_y + 0.01, p.pos.0[2] + 0.01],
        );
        if world.0.query_fluid(eye_probe).in_water {
            p.env.air_supply -= 1;
            if p.env.air_supply <= -20 {
                p.env.air_supply = 0;
                damage.write(DamageMsg {
                    target: p.entity,
                    amount: 2.0,
                    cause: DamageCause::Drown,
                });
            }
        } else if p.env.air_supply < MAX_AIR_SUPPLY {
            p.env.air_supply = (p.env.air_supply + 4).min(MAX_AIR_SUPPLY);
        }

        // 7. Suffocation (`Entity.isInWall`): 0.48 x 1e-6 x 0.48 box around eye height.
        let eye_box = Aabb::new(
            [p.pos.0[0] - 0.24, eye_y - 0.5e-6, p.pos.0[2] - 0.24],
            [p.pos.0[0] + 0.24, eye_y + 0.5e-6, p.pos.0[2] + 0.24],
        );
        let mut suffocating = false;
        'wall_scan: for y in (eye_box.min[1].floor() as i32)..=(eye_box.max[1].floor() as i32) {
            for z in (eye_box.min[2].floor() as i32)..=(eye_box.max[2].floor() as i32) {
                for x in (eye_box.min[0].floor() as i32)..=(eye_box.max[0].floor() as i32) {
                    let bpos = BlockPos([x, y, z]);
                    let Some(state) = world.0.block_at_if_loaded(bpos) else {
                        continue;
                    };
                    if let Some((_, _, sdef)) = reg.state_by_id(state)
                        && sdef.occludes
                        && sdef.collision
                    {
                        suffocating = true;
                        break 'wall_scan;
                    }
                }
            }
        }
        if suffocating {
            damage.write(DamageMsg {
                target: p.entity,
                amount: 1.0,
                cause: DamageCause::InWall,
            });
        }
    }
}

/// Drop pipeline stage 1: increment age, tick down pickup delay, and despawn
/// expired (5 min) or void-fallen drops.
pub(crate) fn drop_age_and_despawn_system(
    registry: Res<EntityRegistry>,
    mut drops: Query<
        (Entity, &NetworkEntityId, &Position, &mut DropLifecycle),
        With<ItemDropMarker>,
    >,
    mut commands: Commands,
    mut out: ResMut<OutputQueue>,
) {
    let mut removed_ids = Vec::new();
    for (entity, net_id, pos, mut life) in &mut drops {
        life.age = life.age.saturating_add(1);
        if life.age >= 6000 || pos.0[1] < f64::from(world::MIN_Y) - 64.0 {
            commands.entity(entity).despawn();
            registry.release_entity_id(net_id.0);
            removed_ids.push(net_id.0);
            continue;
        }
        life.pickup_delay = life.pickup_delay.saturating_sub(1);
    }
    if !removed_ids.is_empty() {
        out.push(GameOutput::WorldEntity(WorldEntitySync::Remove(removed_ids)));
    }
}

/// Generic rigid-body voxel physics system for all non-player physics entities
/// (item drops, future mobs, and projectiles): fluid buoyancy & currents,
/// gravity, trapped-in-block push-out, swept AABB collision with step-up,
/// ground friction, and bounce.
pub(crate) fn entity_physics_system(
    world: Res<VoxelWorld>,
    mut bodies: Query<
        (&mut Position, &mut Velocity, &BoundingBox, &mut PhysicsBody),
        ItemDropNotPlayer,
    >,
) {
    for (mut pos, mut vel, bbox, mut body) in &mut bodies {
        if body.no_physics {
            continue;
        }
        // Skip physics when the entity's current chunk is not loaded in memory so
        // entities never stall the game loop on disk I/O or chunk generation.
        let cur_pos = BlockPos([
            pos.0[0].floor() as i32,
            pos.0[1].floor() as i32,
            pos.0[2].floor() as i32,
        ]);
        if cur_pos.valid() && world.0.block_at_if_loaded(cur_pos).is_none() {
            continue;
        }

        let aabb = bbox.aabb_at(*pos);
        let fluid = world.0.query_fluid(aabb);
        body.in_water = fluid.in_water;
        body.in_lava = fluid.in_lava;
        let flow = fluid.current_impulse(vel.0, false);

        // Vanilla fluid buoyancy/drag (`ItemEntity.setUnderwaterMovement` / `setUnderLavaMovement`)
        // or standard gravity when outside deep fluid.
        if fluid.in_water && fluid.water_height > 0.1 {
            vel.0[0] = vel.0[0] * 0.99 + flow[0];
            vel.0[1] += if vel.0[1] < 0.06 { 5.0e-4 } else { 0.0 } + flow[1];
            vel.0[2] = vel.0[2] * 0.99 + flow[2];
        } else if fluid.in_lava && fluid.lava_height > 0.1 {
            vel.0[0] = vel.0[0] * 0.95 + flow[0];
            vel.0[1] += if vel.0[1] < 0.06 { 5.0e-4 } else { 0.0 } + flow[1];
            vel.0[2] = vel.0[2] * 0.95 + flow[2];
        } else {
            vel.0[1] = (vel.0[1] - body.gravity).max(-3.92);
            if fluid.in_water || fluid.in_lava {
                vel.0[0] += flow[0];
                vel.0[1] += flow[1];
                vel.0[2] += flow[2];
            }
        }

        // Mirror vanilla `ItemEntity.tick` + `Entity.moveTowardsClosestSpace`:
        // when trapped inside a solid block, push toward the nearest open face
        // (NORTH/SOUTH/WEST/EAST/UP) and apply a `noPhysics` step to escape.
        if world.0.has_collision(aabb.deflate(world::COLLISION_EPSILON)) {
            let dir = world::closest_open_space_direction(aabb.center(), |p| {
                world.0.block_at_if_loaded(p)
            });
            let speed = rand::thread_rng().r#gen::<f64>() * 0.2 + 0.1;
            vel.0[0] *= 0.75;
            vel.0[1] *= 0.75;
            vel.0[2] *= 0.75;
            if dir[0] != 0 {
                vel.0[0] = f64::from(dir[0]) * speed;
            } else if dir[1] != 0 {
                vel.0[1] = f64::from(dir[1]) * speed;
            } else if dir[2] != 0 {
                vel.0[2] = f64::from(dir[2]) * speed;
            }
            pos.0[0] += vel.0[0];
            pos.0[1] += vel.0[1];
            pos.0[2] += vel.0[2];
            body.on_ground = false;
            vel.0[0] *= body.air_drag;
            vel.0[1] *= body.air_drag;
            vel.0[2] *= body.air_drag;
            continue;
        }

        let sweep = world
            .0
            .sweep_aabb(aabb, vel.0, body.step_height, body.on_ground);
        pos.0[0] += sweep.delta[0];
        pos.0[1] += sweep.delta[1];
        pos.0[2] += sweep.delta[2];
        body.on_ground = sweep.on_ground;

        if sweep.collided_x {
            vel.0[0] = 0.0;
        }
        if sweep.collided_z {
            vel.0[2] = 0.0;
        }

        let horiz_drag = if sweep.on_ground {
            body.air_drag * body.ground_friction
        } else {
            body.air_drag
        };
        vel.0[0] *= horiz_drag;
        vel.0[2] *= horiz_drag;

        if sweep.collided_y {
            if sweep.on_ground && vel.0[1] < 0.0 && body.bounce > 0.0 {
                vel.0[1] *= -body.bounce;
                if vel.0[1].abs() < 0.05 {
                    vel.0[1] = 0.0;
                }
            } else {
                vel.0[1] = 0.0;
            }
        } else {
            vel.0[1] *= body.air_drag;
        }
    }
}

/// Drop pipeline stage 3: proximity pickup into living players' inventories.
pub(crate) fn drop_pickup_system(
    registry: Res<EntityRegistry>,
    mut drops: Query<PickupDrop, ItemDropNotPlayer>,
    mut players: Query<PickupPlayer, PlayerNotDrop>,
    mut commands: Commands,
    mut dirty_inventories: ResMut<DirtyInventories>,
    mut out: ResMut<OutputQueue>,
) {
    let mut removed_ids = Vec::new();

    for mut drop in &mut drops {
        if drop.life.pickup_delay != 0 {
            continue;
        }
        for mut player in &mut players {
            if player.health.dead || !player.profile.can_interact() {
                continue;
            }
            let dx = player.pos.0[0] - drop.pos.0[0];
            let dy = (player.pos.0[1] + 0.9) - drop.pos.0[1];
            let dz = player.pos.0[2] - drop.pos.0[2];
            if dx * dx + dy * dy + dz * dz <= 2.25 {
                let added = player.inv.give_stack(drop.stack.0);
                if added > 0 {
                    out.push(GameOutput::WorldEntity(WorldEntitySync::Event {
                        entity_id: drop.net_id.0,
                        packet: Box::new(
                            CollectItem {
                                collected_id: drop.net_id.0,
                                collector_id: player.net_id.0,
                                count: i32::from(added),
                            }
                            .into(),
                        ),
                    }));
                    dirty_inventories.mark(player.uuid.0);
                    if added >= drop.stack.0.count {
                        commands.entity(drop.entity).despawn();
                        registry.release_entity_id(drop.net_id.0);
                        removed_ids.push(drop.net_id.0);
                    } else {
                        drop.stack.0.count -= added;
                        out.push(GameOutput::WorldEntity(WorldEntitySync::PatchItemDrop {
                            id: drop.net_id.0,
                            stack: drop.stack.0,
                        }));
                    }
                    break;
                }
            }
        }
    }

    if !removed_ids.is_empty() {
        out.push(GameOutput::WorldEntity(WorldEntitySync::Remove(removed_ids)));
    }
}

/// Drop pipeline stage 4: merge nearby identical item drop stacks.
pub(crate) fn drop_merge_system(
    registry: Res<EntityRegistry>,
    mut drops: Query<MergeDrop, With<ItemDropMarker>>,
    mut commands: Commands,
    mut out: ResMut<OutputQueue>,
) {
    let active: Vec<(Entity, i32)> = drops.iter().map(|d| (d.entity, d.net_id.0)).collect();
    if active.len() < 2 {
        return;
    }

    let mut removed_ids = Vec::new();
    let mut merged = vec![false; active.len()];

    for i in 0..active.len() {
        if merged[i] {
            continue;
        }
        let (e_i, id_i) = active[i];
        let (moving, age_i, max_stack, stack_i, pos_i) = {
            let Ok(d) = drops.get(e_i) else {
                continue;
            };
            let moving = d.vel.0[0].abs() + d.vel.0[2].abs() > 0.003;
            (
                moving,
                d.life.age,
                d.stack.0.definition().max_stack,
                d.stack.0,
                d.pos.0,
            )
        };
        let interval = if moving { 2 } else { 40 };
        if !age_i.is_multiple_of(interval) || stack_i.count >= max_stack {
            continue;
        }
        let mut cur_count = stack_i.count;
        for j in (i + 1)..active.len() {
            if cur_count >= max_stack {
                break;
            }
            if merged[j] {
                continue;
            }
            let (e_j, id_j) = active[j];
            let Ok([mut di, mut dj]) = drops.get_many_mut([e_i, e_j]) else {
                continue;
            };
            let same = di.stack.0.item == dj.stack.0.item && di.stack.0.damage == dj.stack.0.damage;
            if same {
                let dx = pos_i[0] - dj.pos.0[0];
                let dy = pos_i[1] - dj.pos.0[1];
                let dz = pos_i[2] - dj.pos.0[2];
                if dx * dx + dy * dy + dz * dz <= 0.25 {
                    let space = max_stack - di.stack.0.count;
                    let take = space.min(dj.stack.0.count);
                    di.stack.0.count += take;
                    cur_count = di.stack.0.count;
                    di.life.age = di.life.age.min(dj.life.age);
                    di.life.pickup_delay = di.life.pickup_delay.max(dj.life.pickup_delay);
                    out.push(GameOutput::WorldEntity(WorldEntitySync::PatchItemDrop {
                        id: id_i,
                        stack: di.stack.0,
                    }));
                    if take == dj.stack.0.count {
                        commands.entity(e_j).despawn();
                        registry.release_entity_id(id_j);
                        removed_ids.push(id_j);
                        merged[j] = true;
                    } else {
                        dj.stack.0.count -= take;
                        out.push(GameOutput::WorldEntity(WorldEntitySync::PatchItemDrop {
                            id: id_j,
                            stack: dj.stack.0,
                        }));
                    }
                }
            }
        }
    }

    if !removed_ids.is_empty() {
        out.push(GameOutput::WorldEntity(WorldEntitySync::Remove(removed_ids)));
    }
}

/// Drop pipeline stage 5: emit throttled `WorldEntitySync::Move` updates when drops move.
pub(crate) fn drop_network_sync_system(
    mut drops: Query<
        (&NetworkEntityId, &Position, &Velocity, &mut DropSyncState),
        With<ItemDropMarker>,
    >,
    mut out: ResMut<OutputQueue>,
) {
    for (net_id, pos, vel, mut sync) in &mut drops {
        sync.ticks_since_sync = sync.ticks_since_sync.saturating_add(1);
        let dx = pos.0[0] - sync.last_synced_pos[0];
        let dy = pos.0[1] - sync.last_synced_pos[1];
        let dz = pos.0[2] - sync.last_synced_pos[2];
        let moved_sq = dx * dx + dy * dy + dz * dz;
        if moved_sq > 0.04 || (sync.ticks_since_sync >= 20 && moved_sq > 1e-4) {
            sync.last_synced_pos = pos.0;
            sync.ticks_since_sync = 0;
            out.push(GameOutput::WorldEntity(WorldEntitySync::Move {
                id: net_id.0,
                position: pos.0,
                yaw: 0.0,
                pitch: 0.0,
                on_ground: false,
                velocity: vel.0,
            }));
        }
    }
}

/// Advance all loaded furnaces by 1 tick (20 TPS) and refresh any ECS players viewing them.
pub(crate) fn tick_furnaces_system(
    world: Res<VoxelWorld>,
    viewers: Res<ChestViewers>,
    registry: Res<EntityRegistry>,
    mut players: Query<(&mut PlayerContainer, &PlayerInventory), With<PlayerMarker>>,
    mut out: ResMut<OutputQueue>,
) {
    let (changed_positions, mutations) = world.0.tick_furnaces();
    for mutation in mutations {
        out.push(GameOutput::WorldMutated {
            mutation,
            ack: None,
        });
    }
    for pos in changed_positions {
        let Some(furnace) = world.0.furnace_data(pos) else {
            continue;
        };
        let props = furnace.window_properties();
        for viewer_uuid in viewers.others(pos, uuid::Uuid::nil()) {
            let Some(&entity) = registry.players.get(&viewer_uuid) else {
                continue;
            };
            let Ok((mut container, inv)) = players.get_mut(entity) else {
                continue;
            };
            if let Some(open) = container.open.as_mut()
                && matches!(open.kind, ContainerKind::Furnace(fpos) if fpos == pos)
            {
                open.state_id = open.state_id.wrapping_add(1);
                let slots = crate::game::containers::furnace_slots(&furnace, inv);
                out.send_to(
                    viewer_uuid,
                    InventoryContent::container(
                        open.window_id,
                        open.state_id,
                        slots,
                        inv.carried(),
                    ),
                );
                out.send_furnace_props(viewer_uuid, open.window_id, props);
            }
        }
    }
}

/// Advance scheduled block & fluid physics by 1 tick (20 TPS).
pub(crate) fn tick_block_physics_system(world: Res<VoxelWorld>, mut out: ResMut<OutputQueue>) {
    for mutation in world.0.tick_physics() {
        out.push(GameOutput::WorldMutated {
            mutation,
            ack: None,
        });
    }
}

/// Tick-end automatic diff synchronization (`GamePhase::SyncOutputs`), mirroring
/// vanilla `ServerPlayer.doTick()` + `ServerEntity.sendChanges()` +
/// `LivingEntity.detectEquipmentUpdates()`:
/// - Survival vitals (`UpdateHealth`)
/// - Experience (`SetExperience`)
/// - Entity flags & air supply (`EntityMetadata::Player`)
/// - Held items & armor (`EntityEquipment`)
/// - Coalesced player inventory (`InventoryContent`)
pub(crate) fn sync_player_state_system(
    mut dirty_inventories: ResMut<DirtyInventories>,
    registry: Res<EntityRegistry>,
    mut players: Query<SyncPlayer, With<PlayerMarker>>,
    mut out: ResMut<OutputQueue>,
) {
    for mut p in &mut players {
        let uuid = p.uuid.0;
        let entity_id = p.net_id.0;

        // 1. Survival vitals (health / food / saturation).
        let health_bits = p.health.current.to_bits();
        let sat_bits = p.hunger.saturation.to_bits();
        if p.profile.is_survival()
            && (health_bits != p.sync.last_health_bits
                || p.hunger.food != p.sync.last_food
                || sat_bits != p.sync.last_saturation_bits)
        {
            p.sync.last_health_bits = health_bits;
            p.sync.last_food = p.hunger.food;
            p.sync.last_saturation_bits = sat_bits;
            out.send_to(
                uuid,
                UpdateHealth::new(p.health.current, p.hunger.food, p.hunger.saturation),
            );
        }

        // 2. Experience (level / progress / total).
        let xp_prog_bits = p.xp.progress.to_bits();
        if p.xp.level != p.sync.last_xp_level
            || xp_prog_bits != p.sync.last_xp_progress_bits
            || p.xp.total != p.sync.last_xp_total
        {
            p.sync.last_xp_level = p.xp.level;
            p.sync.last_xp_progress_bits = xp_prog_bits;
            p.sync.last_xp_total = p.xp.total;
            out.send_to(
                uuid,
                SetExperience::new(p.xp.progress, p.xp.level, p.xp.total),
            );
        }

        // 3. Shared entity metadata (on_fire / sneaking / sprinting / air_supply).
        let on_fire = p.env.fire_ticks > 0;
        let air_changed = p.env.air_supply != p.sync.last_air_supply;
        if on_fire != p.sync.last_on_fire
            || p.movement.sneaking != p.sync.last_sneaking
            || p.movement.sprinting != p.sync.last_sprinting
            || air_changed
        {
            p.sync.last_on_fire = on_fire;
            p.sync.last_sneaking = p.movement.sneaking;
            p.sync.last_sprinting = p.movement.sprinting;
            p.sync.last_air_supply = p.env.air_supply;
            out.broadcast_viewers(
                uuid,
                true,
                EntityMetadata::Player {
                    id: entity_id,
                    on_fire,
                    sneaking: p.movement.sneaking,
                    sprinting: p.movement.sprinting,
                    air_supply: air_changed.then_some(i32::from(p.env.air_supply)),
                },
            );
        }

        // 4. Equipment (main hand / off hand / 4 armor slots).
        let main_hand = p.inv.hand(Hand::Main);
        let off_hand = p.inv.hand(Hand::Off);
        let armor = p.inv.armor_equipment();
        if main_hand != p.sync.last_main_hand
            || off_hand != p.sync.last_off_hand
            || armor != p.sync.last_armor
        {
            p.sync.last_main_hand = main_hand;
            p.sync.last_off_hand = off_hand;
            p.sync.last_armor = armor;
            out.broadcast_viewers(
                uuid,
                false,
                EntityEquipment {
                    id: entity_id,
                    main_hand,
                    off_hand,
                    armor: Some(armor),
                },
            );
        }
    }

    // 5. Coalesced player inventory sync (at most once per dirty player per tick).
    for uuid in dirty_inventories.drain() {
        if let Some(&entity) = registry.players.get(&uuid)
            && let Ok(p) = players.get(entity)
        {
            out.send_to(uuid, InventoryContent::player(p.inv));
        }
    }
}
