//! Rideable vehicles (boat, minecart, horse) and `SetPassengers (109)` / `MoveVehicle (58)` sync
//! (Phase 8 Step 11).

use std::collections::HashMap;

use uuid::Uuid;

use crate::core::{Aabb, BlockPos, GameRegistries, Identifier, Vec3};
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, EntityKind, PlayerState, Transform,
    VehicleBundle, VehicleData, VehicleKind, Velocity,
};
use crate::protocol::packets::{encode_move_vehicle, encode_set_passengers, ids};

use super::mob_physics::input_scale;
use super::{
    OutboundPacket, ServerLevel,
    player_movement::{clear_path, move_chunks_loaded, valid_motion},
    world_sim::DimChunkCache,
};
use crate::entity::physics::{
    CollisionContext, HORIZONTAL_DRAG, LIVING_GRAVITY, Liquid, VERTICAL_DRAG, fluid_cell,
    fluid_positions, fluid_surface, ground_friction, resolve_block_movement,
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

/// Average block friction under the boat footprint (`AbstractBoat.getGroundFriction`).
fn boat_ground_friction(body: Aabb, mut get: impl FnMut(BlockPos) -> u32) -> f64 {
    let min_x = body.min_x.floor() as i32;
    let max_x = body.max_x.ceil() as i32;
    let min_z = body.min_z.floor() as i32;
    let max_z = body.max_z.ceil() as i32;
    let y = (body.min_y - 0.001).floor() as i32;
    let mut total = 0.0;
    let mut count = 0u32;
    for x in min_x..max_x {
        for z in min_z..max_z {
            let state = get(BlockPos::new(x, y, z));
            if state != 0
                && GameRegistries::global().block_name_static_from_state(state)
                    != Some("minecraft:lily_pad")
            {
                total += ground_friction(state);
                count += 1;
            }
        }
    }
    if count == 0 {
        0.6
    } else {
        total / f64::from(count)
    }
}

fn boat_bubble(body: Aabb, mut get: impl FnMut(BlockPos) -> u32) -> Option<(bool, bool)> {
    let mut bubble = None;
    for pos in fluid_positions(body) {
        let Some(cell) = fluid_cell(get(pos)) else {
            continue;
        };
        let above = get(pos.offset(0, 1, 0));
        let depth = fluid_surface(cell, pos, above) - body.min_y;
        if depth < 0.001 {
            continue;
        }
        if let Some(down) = cell.bubble_down {
            let open = fluid_cell(above).is_none()
                && crate::world::BlockCollisionTable::global()
                    .boxes(above)
                    .is_empty();
            if bubble.is_none() || open {
                bubble = Some((down, open));
            }
        }
    }
    bubble
}

fn is_rail_name(name: &str) -> bool {
    matches!(
        name,
        "minecraft:rail"
            | "minecraft:powered_rail"
            | "minecraft:detector_rail"
            | "minecraft:activator_rail"
    )
}

fn rail_shape(state: u32) -> String {
    crate::core::BlockStateTable::global()
        .properties(state)
        .into_iter()
        .find(|(k, _)| k == "shape")
        .map(|(_, v)| v)
        .unwrap_or_else(|| "north_south".to_owned())
}

/// `AbstractMinecart.exits(shape)`: two unit exit vectors.
fn rail_exits(shape: &str) -> ((f64, f64, f64), (f64, f64, f64)) {
    match shape {
        "east_west" => ((-1., 0., 0.), (1., 0., 0.)),
        "ascending_east" => ((-1., -1., 0.), (1., 0., 0.)),
        "ascending_west" => ((-1., 0., 0.), (1., -1., 0.)),
        "ascending_north" => ((0., -1., -1.), (0., 0., 1.)),
        "ascending_south" => ((0., 0., -1.), (0., -1., 1.)),
        "south_east" => ((0., 0., 1.), (1., 0., 0.)),
        "south_west" => ((0., 0., 1.), (-1., 0., 0.)),
        "north_west" => ((0., 0., -1.), (-1., 0., 0.)),
        "north_east" => ((0., 0., -1.), (1., 0., 0.)),
        _ => ((0., 0., -1.), (0., 0., 1.)),
    }
}

/// OldMinecartBehavior.getPos: project a point onto the rail line and return
/// the rail-aligned center with the vanilla 0.0625 vertical offset.
fn rail_point(bp: BlockPos, shape: &str, x: f64, z: f64) -> (f64, f64, f64) {
    let (a, b) = rail_exits(shape);
    let x0 = f64::from(bp.x) + 0.5 + a.0 * 0.5;
    let y0 = f64::from(bp.y) + 0.0625 + a.1 * 0.5;
    let z0 = f64::from(bp.z) + 0.5 + a.2 * 0.5;
    let x1 = f64::from(bp.x) + 0.5 + b.0 * 0.5;
    let y1 = f64::from(bp.y) + 0.0625 + b.1 * 0.5;
    let z1 = f64::from(bp.z) + 0.5 + b.2 * 0.5;
    let dx = x1 - x0;
    let dy = (y1 - y0) * 2.0;
    let dz = z1 - z0;
    let progress = if dx == 0.0 {
        z - f64::from(bp.z)
    } else if dz == 0.0 {
        x - f64::from(bp.x)
    } else {
        let xx = x - x0;
        let zz = z - z0;
        (xx * dx + zz * dz) * 2.0
    };
    let sx = x0 + dx * progress;
    let mut sy = y0 + dy * progress;
    let sz = z0 + dz * progress;
    if dy < 0.0 {
        sy += 1.0;
    } else if dy > 0.0 {
        sy += 0.5;
    }
    (sx, sy, sz)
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
                    client_driven: false,
                    kind,
                    passenger_id: None,
                    left_paddle: false,
                    right_paddle: false,
                    input_forward: false,
                    input_backward: false,
                    input_left: false,
                    input_right: false,
                    input_jump: false,
                    delta_rotation: 0.0,
                    submerged_ticks: 0,
                    was_airborne: false,
                    bubble_ticks: 0,
                    bubble_down: false,
                    horse_jump_pending: 0.0,
                },
            },
        );
        self.track_spawned_entity(dim, eid);
        eid
    }

    /// Mounts `player_id` onto `vehicle_id` and broadcasts `ClientboundSetPassengersPacket (109)`.
    pub fn mount_vehicle(&mut self, player_id: EntityId, vehicle_id: EntityId) -> bool {
        let Some((dim, vpos, has_passenger, submerged)) = self
            .entities
            .query_one::<(&EntityIdentity, &Transform, &VehicleData)>(vehicle_id)
            .get()
            .ok()
            .map(|(ident, tf, v)| {
                (
                    ident.dimension.clone(),
                    tf.position,
                    v.passenger_id.is_some(),
                    v.submerged_ticks,
                )
            })
        else {
            return false;
        };
        if has_passenger || submerged >= BOAT_EJECT_TICKS {
            return false;
        }
        if !self
            .entities
            .player(player_id)
            .is_some_and(|p| p.riding_vehicle_id.is_none())
        {
            return false;
        }
        if self.entities.dimension(player_id).as_deref() != Some(&dim) {
            return false;
        }
        if let Some((tf, p)) = self
            .entities
            .query_one_mut::<(&mut Transform, &mut PlayerState)>(player_id)
        {
            tf.position = vpos;
            tf.on_ground = false;
            tf.dirty = true;
            p.riding_vehicle_id = Some(vehicle_id);
        }
        if let Some(v) = self.entities.query_one_mut::<&mut VehicleData>(vehicle_id) {
            v.passenger_id = Some(player_id);
            v.client_driven = false;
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
        let dismount_pos = self.find_dismount_position(player_id, vehicle_id);
        if let Some(v) = self.entities.query_one_mut::<&mut VehicleData>(vehicle_id) {
            v.passenger_id = None;
            v.client_driven = false;
            v.left_paddle = false;
            v.right_paddle = false;
            v.input_forward = false;
            v.input_backward = false;
            v.input_left = false;
            v.input_right = false;
            v.input_jump = false;
            v.delta_rotation = 0.0;
            v.horse_jump_pending = 0.0;
        }
        if let Some(pos) = dismount_pos
            && let Some(tf) = self.entities.query_one_mut::<&mut Transform>(player_id)
        {
            tf.position = pos;
            tf.dirty = true;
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

    fn find_dismount_position(&self, player_id: EntityId, vehicle_id: EntityId) -> Option<Vec3> {
        let (vpos, vcol, vyaw, dim) = self
            .entities
            .query_one::<(&EntityIdentity, &Transform, &Collider)>(vehicle_id)
            .get()
            .ok()
            .map(|(ident, tf, col)| (tf.position, *col, tf.yaw, ident.dimension.clone()))?;
        let pcol = self.entities.collider(player_id)?;
        let mut chunks = DimChunkCache::new(&self.dimensions, &self.chunks);
        let cache = chunks.for_dim(&dim);
        let yaw = f64::from(vyaw).to_radians();
        let forward = Vec3::new(-yaw.sin(), 0., yaw.cos());
        let right = Vec3::new(-yaw.cos(), 0., -yaw.sin());
        let left = Vec3::new(-right.x, 0., -right.z);
        let back = Vec3::new(-forward.x, 0., -forward.z);
        let add = |a: Vec3, b: Vec3| Vec3::new(a.x + b.x, a.y + b.y, a.z + b.z);
        let raw = [
            right,
            left,
            add(back, right),
            add(back, left),
            add(forward, right),
            add(forward, left),
            back,
            forward,
        ];
        let reach = vcol.half_width + pcol.half_width + 0.1;
        let context = CollisionContext::default();
        let mut candidates = Vec::new();
        for dir in raw {
            let len = dir.x.hypot(dir.z);
            if len < 1e-6 {
                continue;
            }
            let pos = Vec3::new(
                vpos.x + dir.x / len * reach,
                vpos.y,
                vpos.z + dir.z / len * reach,
            );
            candidates.push(pos);
            candidates.push(Vec3::new(pos.x, pos.y + 0.5, pos.z));
        }
        for pos in candidates {
            let body = pcol.bounding_box(pos);
            if !context.intersects_blocks(body, |p| cache.get_block(p)) {
                return Some(pos);
            }
        }
        Some(vpos)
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
            .filter(|(_, _, id, v)| {
                v.passenger_id == Some(entity_id)
                    && id.dimension == self.entity_dimension(entity_id)
                    && v.kind != VehicleKind::Minecart
            })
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
                Default::default(),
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
                // The passenger can look independently of the vehicle heading.
                ptf.on_ground = on_ground;
                ptf.dirty = true;
            }
        }
        if let Some(v) = self.entities.query_one_mut::<&mut VehicleData>(vehicle_id) {
            v.client_driven = true;
            v.horse_jump_pending = 0.;
        }
        self.entities.set_velocity(vehicle_id, Vec3::ZERO);
        // The controlling client already applied this move. Paper sends
        // ClientboundMoveVehiclePacket only on correction.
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

    /// Integrate unoccupied vehicles, server-driven carts and controlled horses through the block solver.
    pub(super) fn tick_vehicles(&mut self) {
        let regs = GameRegistries::global();
        let table = crate::core::BlockStateTable::global();
        let mut rider_yaws: HashMap<EntityId, f32> = HashMap::new();
        for (ident, tf, _) in self
            .entities
            .query::<(&EntityIdentity, &Transform, &PlayerState)>()
            .iter()
        {
            rider_yaws.insert(ident.id, tf.yaw);
        }
        let mut chunks = DimChunkCache::new(&self.dimensions, &self.chunks);
        let mut eject = Vec::new();
        let mut passenger_moves: Vec<(EntityId, Vec3, bool)> = Vec::new();
        let mut minecart_moves: Vec<(EntityId, String, Vec3, Vec3)> = Vec::new();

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
            if vehicle.kind == VehicleKind::Boat || vehicle.kind == VehicleKind::Minecart {
                water = boat_water(body, |p| cache.get_block(p));
            }
            if vehicle.kind == VehicleKind::Boat {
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
                // AbstractBoat.tickBubbleColumn: 60 ticks above a bubble column
                // launches the boat upward or sinks and ejects it.
                let bubble = boat_bubble(body, |p| cache.get_block(p));
                if bubble.is_none() {
                    vehicle.bubble_ticks = 0;
                    vehicle.bubble_down = false;
                } else {
                    if vehicle.bubble_ticks == 0 {
                        vehicle.bubble_ticks = 60;
                    }
                    if let Some((down, _)) = bubble {
                        vehicle.bubble_down = down;
                    }
                    vehicle.bubble_ticks -= 1;
                    if vehicle.bubble_ticks == 0 {
                        if vehicle.bubble_down {
                            if let Some(pid) = vehicle.passenger_id {
                                eject.push(pid);
                            }
                            velocity.0.y -= 0.7;
                        } else {
                            velocity.0.y = 0.6;
                        }
                    }
                }
            }
            // Keep environment and ejection timers running, but never integrate
            // the same paddle or horse input again after MoveVehicle takes over.
            if vehicle.client_driven && vehicle.passenger_id.is_some() {
                continue;
            }
            let has_input = vehicle.left_paddle
                || vehicle.right_paddle
                || vehicle.input_forward
                || vehicle.input_backward
                || vehicle.input_left
                || vehicle.input_right
                || vehicle.input_jump;
            // Client-authoritative rider boats only integrate when a paddle/input
            // packet is active; idle packets must not apply server gravity.
            if vehicle.kind == VehicleKind::Boat
                && vehicle.passenger_id.is_some()
                && !has_input
                && velocity.0.length_squared() < 1e-12
            {
                vehicle.delta_rotation = 0.0;
                continue;
            }
            if vehicle.kind == VehicleKind::Horse {
                if let Some(pid) = vehicle.passenger_id {
                    let yaw = rider_yaws.get(&pid).copied().unwrap_or(tf.yaw);
                    tf.yaw = yaw;
                    if tf.on_ground && vehicle.horse_jump_pending > 0.0 {
                        let scale = vehicle.horse_jump_pending;
                        velocity.0.y = 0.7 * f64::from(scale);
                        if vehicle.input_forward {
                            let rad = f64::from(yaw).to_radians();
                            velocity.0.x += -rad.sin() * 0.4 * f64::from(scale);
                            velocity.0.z += rad.cos() * 0.4 * f64::from(scale);
                        }
                        vehicle.horse_jump_pending = 0.0;
                    }
                    let forward = if vehicle.input_forward {
                        1.0
                    } else if vehicle.input_backward {
                        -0.25
                    } else {
                        0.0
                    };
                    let strafe =
                        f64::from(i8::from(vehicle.input_right) - i8::from(vehicle.input_left))
                            * 0.5;
                    if forward != 0.0 || strafe != 0.0 {
                        let rad = f64::from(yaw).to_radians();
                        let fwd = Vec3::new(-rad.sin(), 0., rad.cos());
                        let right = Vec3::new(-rad.cos(), 0., -rad.sin());
                        let mx = fwd.x * forward + right.x * strafe;
                        let mz = fwd.z * forward + right.z * strafe;
                        let friction = ground_friction(
                            cache.get_block(Vec3::new(pos.x, pos.y - 1e-6, pos.z).block_pos()),
                        ) as f32;
                        let scale = input_scale(tf.on_ground, friction) * 0.225;
                        velocity.0.x += mx * scale;
                        velocity.0.z += mz * scale;
                    }
                }
            }
            if vehicle.kind == VehicleKind::Boat && vehicle.passenger_id.is_some() {
                let up = vehicle.input_forward || (vehicle.left_paddle && vehicle.right_paddle);
                let down = vehicle.input_backward;
                let mut delta = vehicle.delta_rotation;
                if vehicle.left_paddle {
                    delta -= 1.0;
                }
                if vehicle.right_paddle {
                    delta += 1.0;
                }
                let mut acceleration = 0.0;
                if vehicle.right_paddle != vehicle.left_paddle && !up && !down {
                    acceleration += 0.005;
                }
                tf.yaw += delta;
                if up {
                    acceleration += 0.04;
                }
                if down {
                    acceleration -= 0.005;
                }
                let rad = f64::from(tf.yaw).to_radians();
                velocity.0.x += -rad.sin() * acceleration;
                velocity.0.z += rad.cos() * acceleration;
                vehicle.left_paddle = (vehicle.right_paddle && !vehicle.left_paddle) || up;
                vehicle.right_paddle = (vehicle.left_paddle && !vehicle.right_paddle) || up;
                vehicle.delta_rotation = delta;
            }
            let entering = vehicle.was_airborne && water != BoatWater::Dry;
            vehicle.was_airborne =
                vehicle.kind == VehicleKind::Boat && !tf.on_ground && water == BoatWater::Dry;
            let mut vel = velocity.0;
            let mut on_ground = tf.on_ground;
            let next_pos;
            let mut horse_drag = None;
            if vehicle.kind == VehicleKind::Minecart {
                let mut rail_bp = None;
                for candidate in [bp, bp.offset(0, -1, 0)] {
                    let st = cache.get_block(candidate);
                    if GameRegistries::global()
                        .block_name_static_from_state(st)
                        .is_some_and(is_rail_name)
                    {
                        rail_bp = Some((candidate, st));
                        break;
                    }
                }
                if let Some((rail_pos, st)) = rail_bp {
                    let name = regs.block_name_static_from_state(st).unwrap_or("");
                    let shape = rail_shape(st);
                    let props = table.properties(st);
                    let powered = name == "minecraft:powered_rail"
                        && props.iter().any(|(k, v)| k == "powered" && v == "true");
                    let in_water = water != BoatWater::Dry;
                    let slide = if in_water { 0.0078125 * 0.2 } else { 0.0078125 };
                    match shape.as_str() {
                        "ascending_east" => vel.x -= slide,
                        "ascending_west" => vel.x += slide,
                        "ascending_north" => vel.z += slide,
                        "ascending_south" => vel.z -= slide,
                        _ => {}
                    }
                    let (a, b) = rail_exits(&shape);
                    let (mut x_d, mut z_d) = (b.0 - a.0, b.2 - a.2);
                    let length = (x_d * x_d + z_d * z_d).sqrt().max(1e-9);
                    let dot = vel.x * x_d + vel.z * z_d;
                    if dot < 0.0 {
                        x_d = -x_d;
                        z_d = -z_d;
                    }
                    let pow = vel.x.hypot(vel.z).min(2.0);
                    if pow > 0.0 {
                        vel.x = pow * x_d / length;
                        vel.z = pow * z_d / length;
                    } else {
                        vel.x = 0.0;
                        vel.z = 0.0;
                    }
                    let speed_len = vel.x.hypot(vel.z);
                    if name == "minecraft:powered_rail" && !powered {
                        if speed_len < 0.03 {
                            vel.x = 0.0;
                            vel.z = 0.0;
                        } else {
                            vel.x *= 0.5;
                            vel.z *= 0.5;
                        }
                    }
                    let (rx, ry, rz) = rail_point(rail_pos, &shape, pos.x, pos.z);
                    let scale = if vehicle.passenger_id.is_some() {
                        0.75
                    } else {
                        1.0
                    };
                    let max_speed = if in_water { 0.2 } else { 0.4 };
                    let motion = Vec3::new(
                        (vel.x * scale).clamp(-max_speed, max_speed),
                        0.0,
                        (vel.z * scale).clamp(-max_speed, max_speed),
                    );
                    let hit = resolve_block_movement(
                        // On slopes the cart travels at the high exit before projection.
                        collider.bounding_box(Vec3::new(
                            rx,
                            if shape.starts_with("ascending_") {
                                f64::from(rail_pos.y) + 1.
                            } else {
                                ry
                            },
                            rz,
                        )),
                        motion,
                        0.0,
                        true,
                        |p| cache.get_block(p),
                    );
                    if hit.horizontal_collision {
                        if (hit.delta.x - motion.x).abs() > 1e-9 {
                            vel.x = 0.0;
                        }
                        if (hit.delta.z - motion.z).abs() > 1e-9 {
                            vel.z = 0.0;
                        }
                    }
                    let mut nx = rx + hit.delta.x;
                    let mut nz = rz + hit.delta.z;
                    let mut ny = ry;
                    let (_, slow, _) = (
                        a,
                        if vehicle.passenger_id.is_some() {
                            0.997
                        } else {
                            0.96
                        },
                        b,
                    );
                    let slow = if in_water { slow * 0.95 } else { slow };
                    vel.x *= slow;
                    vel.z *= slow;
                    vel.y = 0.0;
                    let new_bp = BlockPos::new(
                        nx.floor() as i32,
                        rail_pos.y + i32::from(shape.starts_with("ascending_")),
                        nz.floor() as i32,
                    );
                    let new_rail = [new_bp, new_bp.offset(0, -1, 0)].into_iter().find_map(|p| {
                        let s = cache.get_block(p);
                        GameRegistries::global()
                            .block_name_static_from_state(s)
                            .filter(|n| is_rail_name(n))
                            .map(|_| (p, s, ()))
                    });
                    if let Some((np, ns, _)) = new_rail {
                        let nshape = rail_shape(ns);
                        let (sx, sy, sz) = rail_point(np, &nshape, nx, nz);
                        let d = (ny - sy) * 0.05;
                        let horiz = vel.x.hypot(vel.z);
                        if horiz > 0.0 {
                            vel.x *= (horiz + d) / horiz;
                            vel.z *= (horiz + d) / horiz;
                        }
                        nx = sx;
                        nz = sz;
                        ny = sy;
                    }
                    // OldMinecartBehavior applies powered acceleration after movement.
                    if powered {
                        let speed = vel.x.hypot(vel.z);
                        if speed > 0.01 {
                            vel.x += vel.x / speed * 0.06;
                            vel.z += vel.z / speed * 0.06;
                        } else {
                            let mut conductor = |x, z| {
                                crate::world::BlockLightTable::global()
                                    .is_solid_render(cache.get_block(rail_pos.offset(x, 0, z)))
                            };
                            match shape.as_str() {
                                "east_west" if conductor(-1, 0) => vel.x = 0.02,
                                "east_west" if conductor(1, 0) => vel.x = -0.02,
                                "north_south" if conductor(0, -1) => vel.z = 0.02,
                                "north_south" if conductor(0, 1) => vel.z = -0.02,
                                _ => {}
                            }
                        }
                    }
                    next_pos = Vec3::new(nx, ny, nz);
                    on_ground = hit.on_ground;
                    velocity.0 = vel;
                    if next_pos.distance_squared(pos) > 1e-12 || tf.on_ground != on_ground {
                        tf.set_transform(next_pos, None, None, on_ground);
                    }
                    if let Some(pid) = vehicle.passenger_id {
                        passenger_moves.push((pid, next_pos, on_ground));
                    }
                    minecart_moves.push((ident.id, ident.dimension.clone(), next_pos, vel));
                    continue;
                }
                // comeOffTrack: clamp speed, ground drag 0.5, air drag 0.95.
                let in_water = water != BoatWater::Dry;
                let max_speed = if in_water { 0.2 } else { 0.4 };
                vel.x = vel.x.clamp(-max_speed, max_speed);
                vel.z = vel.z.clamp(-max_speed, max_speed);
                vel.y -= if in_water { 0.005 } else { 0.04 };
                let drag = if on_ground { 0.5 } else { 0.95 };
                vel.x *= drag;
                vel.z *= drag;
                if !on_ground {
                    vel.y *= 0.95;
                }
            } else {
                let friction = ground_friction(
                    cache.get_block(Vec3::new(pos.x, pos.y - 1e-6, pos.z).block_pos()),
                );
                let land_drag = if vehicle.kind == VehicleKind::Boat {
                    Some(boat_ground_friction(body, |p| cache.get_block(p)))
                } else {
                    tf.on_ground.then_some(friction)
                };
                let drag = match vehicle.kind {
                    VehicleKind::Boat => water.integrate(&mut vel, body, entering, land_drag),
                    VehicleKind::Minecart => unreachable!(),
                    VehicleKind::Horse => {
                        horse_drag =
                            Some(HORIZONTAL_DRAG * if tf.on_ground { friction } else { 1. });
                        1.
                    }
                };
                vel.x *= drag;
                vel.z *= drag;
            }
            {
                let step = if vehicle.kind == VehicleKind::Horse {
                    1.
                } else {
                    0.
                };
                let hit = resolve_block_movement(
                    collider.bounding_box(pos),
                    vel,
                    step,
                    tf.on_ground,
                    |p| cache.get_block(p),
                );
                next_pos = Vec3::new(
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
                // LivingEntity.travel moves first, then applies gravity and drag.
                if let Some(drag) = horse_drag {
                    vel.y = (vel.y - LIVING_GRAVITY) * VERTICAL_DRAG;
                    vel.x *= drag;
                    vel.z *= drag;
                }
                velocity.0 = vel;
                on_ground = hit.on_ground
                    || (horse_drag.is_some()
                        && tf.on_ground
                        && hit.delta.y == 0.
                        && resolve_block_movement(
                            collider.bounding_box(next_pos),
                            Vec3::new(0., -1e-6, 0.),
                            0.,
                            false,
                            |p| cache.get_block(p),
                        )
                        .on_ground);
            }
            if next_pos == pos && on_ground == tf.on_ground {
                continue;
            }
            tf.set_transform(next_pos, None, None, on_ground);
            if let Some(pid) = vehicle.passenger_id {
                passenger_moves.push((pid, next_pos, on_ground));
            }
            if vehicle.kind == VehicleKind::Minecart {
                let horiz = vel.x.hypot(vel.z);
                if horiz > 0.1 && np_not_zero(next_pos, pos) {
                    minecart_moves.push((ident.id, ident.dimension.clone(), next_pos, vel));
                }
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
        // Minecart collisions push nearby entities and other carts.
        let mut resolved_pairs = std::collections::HashSet::new();
        for (cart_id, dim, cart_pos, cart_vel) in minecart_moves {
            if cart_vel.x.hypot(cart_vel.z) < 0.1 {
                continue;
            }
            let Some(cart_col) = self.entities.collider(cart_id) else {
                continue;
            };
            let box_base = cart_col.bounding_box(cart_pos);
            let hitbox = Aabb::new(
                box_base.min_x - 0.2,
                box_base.min_y,
                box_base.min_z - 0.2,
                box_base.max_x + 0.2,
                box_base.max_y,
                box_base.max_z + 0.2,
            );
            let nearby: Vec<(EntityId, Vec3)> = self
                .entities
                .query::<(&EntityIdentity, &Transform, &Collider)>()
                .iter()
                .filter(|(ident, tf, col)| {
                    ident.id != cart_id
                        && ident.dimension == dim
                        && ident.kind != EntityKind::Player
                        && hitbox.intersects(&col.bounding_box(tf.position))
                })
                .map(|(ident, tf, _)| (ident.id, tf.position))
                .collect();
            for (other, other_pos) in nearby {
                let dx = other_pos.x - cart_pos.x;
                let dz = other_pos.z - cart_pos.z;
                let dist = dx.hypot(dz);
                if dist < 1e-2 {
                    continue;
                }
                let factor = (1.0 / dist).min(1.0) * 0.1 * 0.5;
                let xa = dx / dist * factor;
                let za = dz / dist * factor;
                let other_is_cart = self.entities.kind(other) == Some(EntityKind::Vehicle)
                    && self
                        .entities
                        .get_comp::<VehicleData>(other)
                        .is_some_and(|v| v.kind == VehicleKind::Minecart);
                if other_is_cart {
                    if !resolved_pairs.insert((cart_id.min(other), cart_id.max(other))) {
                        continue;
                    }
                    let cart_vel = self.entities.velocity(cart_id).unwrap_or(cart_vel);
                    let other_vel = self.entities.velocity(other).unwrap_or(Vec3::ZERO);
                    let xdd = (other_vel.x + cart_vel.x) / 2.0;
                    let zdd = (other_vel.z + cart_vel.z) / 2.0;
                    let new_cart = Vec3::new(
                        cart_vel.x * 0.2 + xdd - xa,
                        cart_vel.y,
                        cart_vel.z * 0.2 + zdd - za,
                    );
                    let new_other = Vec3::new(
                        other_vel.x * 0.2 + xdd + xa,
                        other_vel.y,
                        other_vel.z * 0.2 + zdd + za,
                    );
                    self.entities.set_velocity(cart_id, new_cart);
                    self.entities.set_velocity(other, new_other);
                } else {
                    if let Some(v) = self.entities.query_one_mut::<&mut Velocity>(cart_id) {
                        v.0.x -= xa;
                        v.0.z -= za;
                    }
                    if let Some(v) = self.entities.query_one_mut::<&mut Velocity>(other) {
                        v.0.x += xa / 4.0;
                        v.0.z += za / 4.0;
                    }
                }
            }
        }
    }
}

fn np_not_zero(a: Vec3, b: Vec3) -> bool {
    a.distance_squared(b) > 1e-12
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boat_bubble_detection_includes_cell_below_hull() {
        let bubble = crate::core::BlockStateTable::global()
            .state_id_from_str_pairs("minecraft:bubble_column", &[("drag", "false")])
            .unwrap();
        let body = Collider::new(1.375 / 2., 0.5625).bounding_box(Vec3::new(8.5, -47.478, 8.5));
        let found = boat_bubble(body, |p| {
            if p.x == 8 && p.y == -48 && p.z == 8 {
                bubble
            } else {
                0
            }
        });
        assert_eq!(found, Some((false, true)));
    }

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
