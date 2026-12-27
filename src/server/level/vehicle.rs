//! Rideable vehicles (boat, minecart, horse) and `SetPassengers (109)` / `MoveVehicle (58)` sync
//! (Phase 8 Step 11).

use uuid::Uuid;

use crate::core::{Aabb, BlockPos, GameRegistries, Identifier, Vec3};
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, EntityKind, PlayerState, Transform,
    VehicleBundle, VehicleData, VehicleKind, Velocity,
};
use crate::protocol::packets::{encode_move_vehicle, encode_set_passengers, ids};

use super::{
    OutboundPacket, ServerLevel,
    player_movement::{clear_path, move_chunks_loaded, valid_motion},
    world_sim::DimChunkCache,
};
use crate::entity::physics::{
    HORIZONTAL_DRAG, LIVING_GRAVITY, Liquid, VERTICAL_DRAG, fluid_cell, fluid_surface,
    ground_friction, resolve_block_movement,
};

const BOAT_EJECT_TICKS: u8 = 60;

#[derive(Clone, Copy, Debug, PartialEq)]
enum BoatWater {
    Dry,
    Surface(f64),
    Submerged { flowing: bool, surface: f64 },
}

// Paper checks the top of the hull first. Flowing water covering any
// portion of the rim takes precedence over source water.
fn boat_water(body: Aabb, mut get: impl FnMut(BlockPos) -> u32) -> BoatWater {
    let mut bottom = body.min_y;
    let mut top = body.max_y + 0.001;
    let mut flowing = false;
    for x in body.min_x.floor() as i32..body.max_x.ceil() as i32 {
        for z in body.min_z.floor() as i32..body.max_z.ceil() as i32 {
            for y in body.min_y.floor() as i32..(body.max_y + 0.001).ceil() as i32 {
                let p = BlockPos::new(x, y, z);
                let Some(cell) = fluid_cell(get(p)).filter(|c| c.kind == Liquid::Water) else {
                    continue;
                };
                let surface = fluid_surface(cell, p, get(p.offset(0, 1, 0)));
                if surface > body.max_y + 0.001 {
                    flowing |= cell.level != 0;
                    top = top.max(surface);
                }
                if f64::from(y) < body.min_y + 0.001 {
                    bottom = bottom.max(surface);
                }
            }
        }
    }
    if top > body.max_y + 0.001 {
        BoatWater::Submerged {
            flowing,
            surface: top,
        }
    } else if bottom > body.min_y {
        BoatWater::Surface(bottom)
    } else {
        BoatWater::Dry
    }
}

impl BoatWater {
    /// AbstractBoat.floatBoat, including the first tick after entering water.
    fn integrate(
        self,
        vel: &mut Vec3,
        body: Aabb,
        was_airborne: bool,
        land_drag: Option<f64>,
    ) -> f64 {
        let height = body.max_y - body.min_y;
        match self {
            Self::Surface(surface) | Self::Submerged { surface, .. } if was_airborne => {
                vel.y = surface - height + 0.101 - body.min_y;
                1.
            }
            Self::Surface(surface) => {
                let buoyancy = (surface - body.min_y) / height;
                vel.y = (vel.y - 0.04 + buoyancy * (0.04 / 0.65)) * 0.75;
                0.9
            }
            Self::Submerged { flowing: true, .. } => {
                vel.y -= 0.0007;
                0.9
            }
            Self::Submerged { flowing: false, .. } => {
                vel.y = (vel.y - 0.04 + 0.01 * (0.04 / 0.65)) * 0.75;
                0.45
            }
            Self::Dry => {
                vel.y -= 0.04;
                land_drag.unwrap_or(0.9)
            }
        }
    }
}

impl ServerLevel {
    /// Spawns a rideable vehicle (`Boat`, `Minecart`, or `Horse`) in `dim` at `pos`.
    pub fn spawn_vehicle(&mut self, dim: &str, kind: VehicleKind, pos: Vec3) -> EntityId {
        let eid = self
            .next_entity_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let type_name = match kind {
            VehicleKind::Boat => "minecraft:oak_boat",
            VehicleKind::Minecart => "minecraft:minecart",
            VehicleKind::Horse => "minecraft:horse",
        };
        let entity_type_id = Identifier::parse(type_name)
            .ok()
            .and_then(|id| GameRegistries::global().entity_types.id_of(&id))
            .unwrap_or(0);
        let uuid = Uuid::new_v4();
        self.entities.spawn_bundle(
            eid,
            uuid,
            VehicleBundle {
                identity: EntityIdentity {
                    id: eid,
                    uuid,
                    entity_type_id,
                    kind: EntityKind::Vehicle,
                    dimension: dim.to_owned(),
                },
                transform: Transform::new(pos, 0.0, 0.0, true),
                velocity: Velocity::ZERO,
                collider: match kind {
                    VehicleKind::Boat => Collider::new(1.375 / 2., 0.5625),
                    VehicleKind::Horse => Collider::new(1.3964844 / 2., 1.6),
                    VehicleKind::Minecart => Collider::new(0.49, 0.7),
                },
                activation: ActivationState::default(),
                vehicle: VehicleData {
                    kind,
                    passenger_id: None,
                    left_paddle: false,
                    right_paddle: false,
                    submerged_ticks: 0,
                    was_airborne: false,
                },
            },
        );
        self.track_spawned_entity(dim, eid);
        eid
    }

    /// Mounts `player_id` onto `vehicle_id` and broadcasts `ClientboundSetPassengersPacket (109)`.
    pub fn mount_vehicle(&mut self, player_id: EntityId, vehicle_id: EntityId) -> bool {
        let Some((dim, vpos)) = self
            .entities
            .query_one_mut::<(&EntityIdentity, &Transform, &mut VehicleData)>(vehicle_id)
            .and_then(|(ident, tf, v)| {
                if v.passenger_id.is_some() || v.submerged_ticks >= BOAT_EJECT_TICKS {
                    return None;
                }
                v.passenger_id = Some(player_id);
                Some((ident.dimension.clone(), tf.position))
            })
        else {
            return false;
        };
        if let Some((tf, p)) = self
            .entities
            .query_one_mut::<(&mut Transform, &mut PlayerState)>(player_id)
        {
            tf.position = vpos;
            tf.dirty = true;
            p.riding_vehicle_id = Some(vehicle_id);
        }
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_SET_PASSENGERS,
            encode_set_passengers(vehicle_id, &[player_id]),
        );
        let passenger_already_observing = self
            .dimensions
            .get(&dim)
            .and_then(|d| d.runtime.tracker.observers_of(vehicle_id))
            .is_some_and(|obs| obs.contains(&player_id));
        self.broadcast_to_observers(&dim, vehicle_id, false, pkt.clone());
        if !passenger_already_observing {
            self.send_to(player_id, pkt);
        }
        true
    }

    /// Dismounts `player_id` from their current vehicle and broadcasts empty `SetPassengers (109)`.
    pub fn dismount_vehicle(&mut self, player_id: EntityId) {
        let Some(vehicle_id) = self
            .entities
            .player_mut(player_id)
            .and_then(|p| p.riding_vehicle_id.take())
        else {
            return;
        };
        let dim = self.entity_dimension(vehicle_id).to_owned();
        if let Some(v) = self.entities.query_one_mut::<&mut VehicleData>(vehicle_id) {
            v.passenger_id = None;
            v.left_paddle = false;
            v.right_paddle = false;
        }
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_SET_PASSENGERS,
            encode_set_passengers(vehicle_id, &[]),
        );
        let passenger_already_observing = self
            .dimensions
            .get(&dim)
            .and_then(|d| d.runtime.tracker.observers_of(vehicle_id))
            .is_some_and(|obs| obs.contains(&player_id));
        self.broadcast_to_observers(&dim, vehicle_id, false, pkt.clone());
        if !passenger_already_observing {
            self.send_to(player_id, pkt);
        }
    }

    /// Handles `ServerboundMoveVehicle (34)` from a mounted player.
    pub(super) fn handle_move_vehicle(
        &mut self,
        entity_id: EntityId,
        position: Vec3,
        yaw: f32,
        pitch: f32,
        on_ground: bool,
    ) {
        let Some(vehicle_id) = self
            .with_player(entity_id, |p| {
                p.riding_vehicle_id
                    .filter(|_| p.pending_teleport_id.is_none())
            })
            .flatten()
        else {
            return;
        };
        let Some((from, collider, dim, kind)) = self
            .entities
            .query_one::<(&Transform, &Collider, &EntityIdentity, &VehicleData)>(vehicle_id)
            .get()
            .ok()
            .map(|(tf, col, id, v)| (*tf, *col, id.dimension.clone(), v.kind))
        else {
            return;
        };
        let valid = valid_motion(from.position, position, Some(yaw), Some(pitch))
            && self.within_move_budget(entity_id, vehicle_id, from.position, position, false);
        let mut chunks = DimChunkCache::new(&self.dimensions, &self.chunks);
        let cache = chunks.for_dim(&dim);
        let step = if kind == VehicleKind::Horse { 1. } else { 0. };
        let check_chunks = self
            .dimensions
            .get(&dim)
            .is_some_and(|d| d.runtime.prevent_moving_into_unloaded_chunks);
        if !valid
            || (check_chunks
                && (!move_chunks_loaded(cache, collider, from.position, position)
                    || !self
                        .entities
                        .collider(entity_id)
                        .zip(self.entities.position(entity_id))
                        .is_some_and(|(rider, pos)| {
                            valid_motion(pos, position, None, None)
                                && move_chunks_loaded(cache, rider, pos, position)
                        })))
            || !clear_path(
                cache,
                collider,
                from.position,
                position,
                step,
                from.on_ground,
            )
        {
            self.send_to(
                entity_id,
                OutboundPacket::new(
                    ids::PLAY_CB_MOVE_VEHICLE,
                    encode_move_vehicle(from.position, from.yaw, from.pitch),
                ),
            );
            return;
        }
        let on_ground = if cache.is_loaded(position.block_pos().chunk_pos()) {
            resolve_block_movement(
                collider.bounding_box(position),
                Vec3::new(0., -1e-5, 0.),
                0.,
                false,
                |p| cache.get_block(p),
            )
            .on_ground
        } else {
            on_ground
        };
        if let (Some(vh), Some(ph)) = (
            self.entities.handle(vehicle_id),
            self.entities.handle(entity_id),
        ) && vh != ph
        {
            let mut tf_view = self.entities.view_mut::<&mut Transform>();
            if let [Some(vtf), Some(ptf)] = tf_view.get_disjoint_mut([vh, ph]) {
                vtf.position = position;
                vtf.yaw = yaw;
                vtf.pitch = pitch;
                vtf.on_ground = on_ground;
                vtf.dirty = true;
                ptf.position = position;
                ptf.yaw = yaw;
                ptf.pitch = pitch;
                ptf.on_ground = on_ground;
                ptf.dirty = true;
            }
        }
        self.send_to(
            entity_id,
            OutboundPacket::new(
                ids::PLAY_CB_MOVE_VEHICLE,
                encode_move_vehicle(position, yaw, pitch),
            ),
        );
    }

    /// Handles `ServerboundPaddleBoat (35)` from a mounted player.
    pub(super) fn handle_paddle_boat(&mut self, entity_id: EntityId, left: bool, right: bool) {
        let Some(vehicle_id) = self
            .with_player(entity_id, |p| p.riding_vehicle_id)
            .flatten()
        else {
            return;
        };
        if let Some(v) = self.entities.query_one_mut::<&mut VehicleData>(vehicle_id) {
            v.left_paddle = left;
            v.right_paddle = right;
        }
    }

    /// Integrate unoccupied vehicles and server-driven carts through the block solver.
    pub(super) fn tick_vehicles(&mut self) {
        let regs = GameRegistries::global();
        let table = crate::core::BlockStateTable::global();
        let mut chunks = DimChunkCache::new(&self.dimensions, &self.chunks);
        let mut eject = Vec::new();
        let mut passenger_moves: Vec<(EntityId, Vec3, bool)> = Vec::new();

        for (ident, tf, velocity, vehicle, collider) in self.entities.query_mut::<(
            &EntityIdentity,
            &mut Transform,
            &mut Velocity,
            &mut VehicleData,
            &Collider,
        )>() {
            self.profile
                .count(crate::server::level::TickPhase::Vehicles, 1);
            let cache = chunks.for_dim(&ident.dimension);
            let pos = tf.position;
            let bp = pos.block_pos();
            if !cache.is_loaded(bp.chunk_pos()) {
                continue;
            }
            let body = collider.bounding_box(pos);
            let mut water = BoatWater::Dry;
            if vehicle.kind == VehicleKind::Boat {
                water = boat_water(body, |p| cache.get_block(p));
                if matches!(water, BoatWater::Submerged { .. }) {
                    vehicle.submerged_ticks = vehicle.submerged_ticks.saturating_add(1);
                    if vehicle.submerged_ticks >= BOAT_EJECT_TICKS
                        && let Some(pid) = vehicle.passenger_id
                    {
                        eject.push(pid);
                    }
                } else {
                    vehicle.submerged_ticks = 0;
                }
            }
            // The rider drives movement, but water contact still advances.
            if vehicle.kind != VehicleKind::Minecart && vehicle.passenger_id.is_some() {
                vehicle.was_airborne = false;
                velocity.0 = Vec3::ZERO;
                continue;
            }
            let entering = vehicle.was_airborne && water != BoatWater::Dry;
            vehicle.was_airborne =
                vehicle.kind == VehicleKind::Boat && !tf.on_ground && water == BoatWater::Dry;
            let st = cache.get_block(bp);
            let name = regs.block_name_static_from_state(st).unwrap_or("");
            let rail = vehicle.kind == VehicleKind::Minecart && name.ends_with("rail");
            let mut vel = velocity.0;
            if rail {
                vel.y = 0.;
                let props = table.properties(st);
                let shape = props
                    .iter()
                    .find(|(k, _)| k == "shape")
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("north_south");
                let powered = name == "minecraft:powered_rail"
                    && props.iter().any(|(k, v)| k == "powered" && v == "true");

                if powered {
                    match shape {
                        "east_west" | "ascending_east" | "ascending_west" => {
                            let sign = if vel.x < 0.0 { -1.0 } else { 1.0 };
                            vel.x = (vel.x + sign * 0.06).clamp(-0.4, 0.4);
                            vel.z = 0.0;
                        }
                        _ => {
                            let sign = if vel.z < 0.0 { -1.0 } else { 1.0 };
                            vel.z = (vel.z + sign * 0.06).clamp(-0.4, 0.4);
                            vel.x = 0.0;
                        }
                    }
                } else {
                    vel.x *= 0.96;
                    vel.z *= 0.96;
                }
            } else {
                let friction = ground_friction(
                    cache.get_block(Vec3::new(pos.x, pos.y - 1e-6, pos.z).block_pos()),
                );
                let drag = match vehicle.kind {
                    VehicleKind::Boat => {
                        water.integrate(&mut vel, body, entering, tf.on_ground.then_some(friction))
                    }
                    VehicleKind::Minecart => {
                        vel.y -= 0.04;
                        if tf.on_ground { 0.5 } else { 0.95 }
                    }
                    VehicleKind::Horse => {
                        vel.y = (vel.y - LIVING_GRAVITY) * VERTICAL_DRAG;
                        HORIZONTAL_DRAG * if tf.on_ground { friction } else { 1. }
                    }
                };
                vel.x *= drag;
                vel.z *= drag;
            }
            let step = if vehicle.kind == VehicleKind::Horse {
                1.
            } else {
                0.
            };
            let hit =
                resolve_block_movement(collider.bounding_box(pos), vel, step, tf.on_ground, |p| {
                    cache.get_block(p)
                });
            let next_pos = Vec3::new(
                pos.x + hit.delta.x,
                pos.y + hit.delta.y,
                pos.z + hit.delta.z,
            );
            if !cache.is_loaded(next_pos.block_pos().chunk_pos()) {
                velocity.0 = Vec3::ZERO;
                continue;
            }
            hit.stop_blocked_axes(&mut vel);
            if hit.vertical_collision || entering {
                vel.y = 0.;
            }
            velocity.0 = vel;
            let grounded = rail || hit.on_ground;
            if next_pos == pos && grounded == tf.on_ground {
                continue;
            }
            tf.set_transform(next_pos, None, None, grounded);
            if let Some(pid) = vehicle.passenger_id {
                passenger_moves.push((pid, next_pos, grounded));
            }
        }

        for pid in eject {
            self.dismount_vehicle(pid);
        }
        for (pid, next_pos, grounded) in passenger_moves {
            if let Some(tf) = self.entities.query_one_mut::<&mut Transform>(pid) {
                tf.set_transform(next_pos, None, None, grounded);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn submerged_drag_depends_on_water_covering_the_rim() {
        let water = GameRegistries::global()
            .block_state_id("minecraft:water")
            .unwrap();
        let flowing = crate::core::BlockStateTable::global().with_property(water, "level", "1");
        let body = Collider::new(1.375 / 2., 0.5625).bounding_box(Vec3::new(0.5, 0., 0.5));
        for (edge, drag, dy) in [
            (water, 0.45, (-0.04 + 0.01 * 0.04 / 0.65) * 0.75),
            (flowing, 0.9, -0.0007),
        ] {
            let status = boat_water(body, |p| match (p.x, p.y, p.z) {
                (0, 0, 0) => water,
                (1, 0, 0) => edge,
                _ => 0,
            });
            let mut vel = Vec3::ZERO;
            assert_eq!(status.integrate(&mut vel, body, false, None), drag);
            assert!((vel.y - dy).abs() < 1e-9);
            status.integrate(&mut vel, body, true, None);
            assert!((body.max_y + vel.y - (8. / 9. + 0.101)).abs() < 1e-9);
        }
    }
}
