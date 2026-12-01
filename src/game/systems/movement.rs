//! Declarative ECS handlers for player movement, survival exhaustion, void/fall
//! damage, death, entity actions, arm swings, and respawn.
use super::combat::apply_damage_to_player;
use crate::{
    game::{
        DamageCause, Player,
        components::{
            BoundingBox, CombatState, EnvironmentState, Experience, Health, Hunger, MovementState,
            NetworkEntityId, PlayerActivity, PlayerContainer, PlayerInventory, PlayerMarker,
            PlayerProfile, PlayerSyncTracker, PlayerViewState, Position, Rotation, add_exhaustion,
            entity_pose,
        },
        events::SpawnDropMsg,
        io::GameOutput,
        resources::{DirtyInventories, EntityRegistry, OutputQueue, TickClock, VoxelWorld},
    },
    protocol::packets::play_entities::SwingAnimation,
    world,
};
use bevy_ecs::{
    prelude::{MessageWriter, Query, Res, ResMut, With},
    query::QueryData,
    system::SystemParam,
};
use uuid::Uuid;

#[derive(QueryData)]
#[query_data(mutable)]
pub(crate) struct MovingPlayer {
    net_id: &'static NetworkEntityId,
    profile: &'static mut PlayerProfile,
    pos: &'static mut Position,
    rot: &'static mut Rotation,
    movement: &'static mut MovementState,
    health: &'static mut Health,
    hunger: &'static mut Hunger,
    combat: &'static mut CombatState,
    env: &'static mut EnvironmentState,
    xp: &'static mut Experience,
    activity: &'static mut PlayerActivity,
    inv: &'static mut PlayerInventory,
    container: &'static mut PlayerContainer,
    view: &'static mut PlayerViewState,
    sync: &'static mut PlayerSyncTracker,
}

#[derive(SystemParam)]
pub(crate) struct MovementCtx<'w, 's> {
    clock: Res<'w, TickClock>,
    world: Res<'w, VoxelWorld>,
    registry: Res<'w, EntityRegistry>,
    players: Query<'w, 's, MovingPlayer, With<PlayerMarker>>,
    drops: MessageWriter<'w, SpawnDropMsg>,
    dirty_inventories: ResMut<'w, DirtyInventories>,
    out: ResMut<'w, OutputQueue>,
}

pub(crate) fn apply_move(
    ctx: &mut MovementCtx,
    uuid: Uuid,
    position: Option<[f64; 3]>,
    rotation: Option<[f32; 2]>,
    on_ground: bool,
) {
    let tick = ctx.clock.tick;
    let Some(&entity) = ctx.registry.players.get(&uuid) else {
        return;
    };
    let Ok(mut p) = ctx.players.get_mut(entity) else {
        return;
    };
    if p.view.pending_teleport {
        return;
    }

    if let Some(target_pos) = position
        && !Player::position_in_bounds(target_pos)
    {
        let spawn = ctx.world.0.spawn_position();
        p.pos.0 = spawn;
        *p.rot = Rotation::default();
        p.movement.on_ground = false;
        p.movement.fall_distance = 0.0;
        p.view.pending_teleport = true;
        ctx.out.push(GameOutput::PlayerTeleported {
            uuid,
            position: spawn,
            yaw: 0.0,
            pitch: 0.0,
        });
        return;
    }

    let old_pos = p.pos.0;
    let was_on_ground = p.movement.on_ground;
    if let Some(pos) = position {
        p.pos.0 = pos;
    }
    if let Some([yaw, pitch]) = rotation {
        p.rot.yaw = yaw;
        p.rot.pitch = pitch;
    }
    p.movement.on_ground = on_ground;

    let is_survival = p.profile.is_survival();
    let is_dead = p.health.dead || p.health.current <= 0.0;

    let pose = entity_pose(*p.pos, *p.rot, *p.movement);
    ctx.out.push(GameOutput::PlayerPoseUpdated { uuid, pose });

    if is_survival && !is_dead {
        let [old_x, old_y, old_z] = old_pos;
        let [px, py, pz] = p.pos.0;
        let horiz = ((px - old_x).powi(2) + (pz - old_z).powi(2)).sqrt();
        if p.movement.sprinting && horiz > 0.0 && horiz < 10.0 {
            add_exhaustion(&mut p.hunger, true, false, 0.1 * horiz as f32);
        }
        if was_on_ground && !on_ground && py > old_y {
            add_exhaustion(
                &mut p.hunger,
                true,
                false,
                if p.movement.sprinting { 0.2 } else { 0.05 },
            );
        }

        if py < f64::from(world::MIN_Y) - 64.0 {
            apply_damage_to_player(
                uuid,
                p.net_id.0,
                &p.profile,
                *p.pos,
                &mut p.movement,
                &mut p.health,
                &mut p.env,
                &mut p.xp,
                &mut p.activity,
                &mut p.inv,
                4.0,
                &DamageCause::OutOfWorld,
                tick,
                &mut ctx.drops,
                &mut ctx.dirty_inventories,
                &mut ctx.out,
            );
        } else {
            let fluid = ctx
                .world
                .0
                .query_fluid(BoundingBox::player().aabb_at(*p.pos));
            if fluid.in_water || fluid.in_lava {
                p.movement.fall_distance = 0.0;
            } else if on_ground {
                let fell = std::mem::take(&mut p.movement.fall_distance);
                if fell > 3.0 {
                    let damage = (fell - 3.0).ceil() as f32;
                    apply_damage_to_player(
                        uuid,
                        p.net_id.0,
                        &p.profile,
                        *p.pos,
                        &mut p.movement,
                        &mut p.health,
                        &mut p.env,
                        &mut p.xp,
                        &mut p.activity,
                        &mut p.inv,
                        damage,
                        &DamageCause::Fall,
                        tick,
                        &mut ctx.drops,
                        &mut ctx.dirty_inventories,
                        &mut ctx.out,
                    );
                }
            } else if py < old_y {
                p.movement.fall_distance += old_y - py;
            }
        }
    }
}

pub(crate) fn apply_entity_action(ctx: &mut MovementCtx, uuid: Uuid, action: i32) {
    let Some(&entity) = ctx.registry.players.get(&uuid) else {
        return;
    };
    let Ok(mut p) = ctx.players.get_mut(entity) else {
        return;
    };
    match action {
        0 => p.movement.sneaking = true,
        1 => p.movement.sneaking = false,
        3 => p.movement.sprinting = true,
        4 => p.movement.sprinting = false,
        _ => {}
    }
}

pub(crate) fn apply_arm_animation(ctx: &mut MovementCtx, uuid: Uuid, hand: i32) {
    let Some(&entity) = ctx.registry.players.get(&uuid) else {
        return;
    };
    if let Ok(p) = ctx.players.get(entity) {
        ctx.out.broadcast_viewers(
            uuid,
            false,
            SwingAnimation {
                id: p.net_id.0,
                hand,
            },
        );
    }
}

pub(crate) fn apply_respawn(ctx: &mut MovementCtx, uuid: Uuid) {
    let Some(&entity) = ctx.registry.players.get(&uuid) else {
        return;
    };
    let Ok(mut p) = ctx.players.get_mut(entity) else {
        return;
    };
    if !p.health.dead {
        return;
    }

    let world_spawn = ctx.world.0.spawn_position();
    let mut missing_bed = false;
    let spawn = if let Some(bed_pos) = p.profile.respawn_point {
        let is_bed = bed_pos.valid()
            && ctx
                .world
                .0
                .block_at_if_loaded(bed_pos)
                .and_then(|state| crate::game::registry().state_by_id(state))
                .is_some_and(|(_, def, _)| def.name.ends_with("_bed"));
        if is_bed {
            [
                f64::from(bed_pos.0[0]) + 0.5,
                f64::from(bed_pos.0[1]) + 0.6,
                f64::from(bed_pos.0[2]) + 0.5,
            ]
        } else {
            missing_bed = true;
            world_spawn
        }
    } else {
        world_spawn
    };

    if missing_bed {
        p.profile.respawn_point = None;
    }
    p.pos.0 = spawn;
    *p.rot = Rotation::default();
    *p.movement = MovementState::default();
    *p.health = Health::default();
    *p.hunger = Hunger::default();
    *p.combat = CombatState::default();
    *p.env = EnvironmentState::default();
    *p.xp = Experience::default();
    *p.activity = PlayerActivity::default();
    p.container.open = None;
    p.view.tracked_chunks.clear();
    p.view.pending_teleport = true;

    let pose = entity_pose(*p.pos, *p.rot, *p.movement);
    // `PlayerRespawned` sends fresh UpdateHealth, SetExperience, and InventoryContent directly.
    p.sync
        .record_vitals(p.health.current, p.hunger.food, p.hunger.saturation);
    p.sync.record_experience(*p.xp);
    ctx.dirty_inventories.clear(uuid);
    ctx.out.push(GameOutput::PlayerPoseUpdated { uuid, pose });
    ctx.out.push(GameOutput::PlayerRespawned {
        uuid,
        spawn,
        game_mode: p.profile.game_mode,
        health: p.health.current,
        food: p.hunger.food,
        saturation: p.hunger.saturation,
        missing_bed,
        inventory: Box::new(p.inv.0.clone()),
    });
}
