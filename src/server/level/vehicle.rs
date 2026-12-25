//! Rideable vehicles (boat, minecart, horse) and `SetPassengers (109)` / `MoveVehicle (58)` sync
//! (Phase 8 Step 11).

use uuid::Uuid;

use crate::core::{GameRegistries, Identifier, Vec3};
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, EntityKind, PlayerState, Transform,
    VehicleBundle, VehicleData, VehicleKind, Velocity,
};
use crate::protocol::packets::{encode_move_vehicle, encode_set_passengers, ids};

use super::{OutboundPacket, ServerLevel};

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
                collider: Collider::new(0.7, 0.6),
                activation: ActivationState::default(),
                vehicle: VehicleData {
                    kind,
                    passenger_id: None,
                    left_paddle: false,
                    right_paddle: false,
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
                if v.passenger_id.is_some() {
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
            .with_player(entity_id, |p| p.riding_vehicle_id)
            .flatten()
        else {
            return;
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

    /// Ticks minecarts on rails (guided along rail shape and accelerated by powered rails).
    pub(super) fn tick_vehicles(&mut self) {
        let regs = GameRegistries::global();
        let table = crate::core::BlockStateTable::global();
        let dimensions = &self.dimensions;
        let fallback_chunks = &self.chunks;
        let mut passenger_moves: Vec<(EntityId, Vec3)> = Vec::new();

        for (ident, tf, velocity, vehicle) in
            self.entities
                .query_mut::<(&EntityIdentity, &mut Transform, &mut Velocity, &VehicleData)>()
        {
            self.profile
                .count(crate::server::level::TickPhase::Vehicles, 1);
            if vehicle.kind != VehicleKind::Minecart {
                continue;
            }
            let pos = tf.position;
            let mut vel = velocity.0;
            let bp = pos.block_pos();
            let st =
                super::world_sim::block_sync_in(dimensions, fallback_chunks, &ident.dimension, bp);
            let Some(name) = regs.block_name_from_state(st) else {
                continue;
            };
            if !name.ends_with("rail") {
                continue;
            }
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

            if vel.x.abs() < 1e-4 && vel.z.abs() < 1e-4 {
                continue;
            }
            let next_pos = Vec3::new(pos.x + vel.x, pos.y, pos.z + vel.z);
            tf.position = next_pos;
            velocity.0 = vel;
            tf.dirty = true;
            if let Some(pid) = vehicle.passenger_id {
                passenger_moves.push((pid, next_pos));
            }
        }

        for (pid, next_pos) in passenger_moves {
            if let Some(tf) = self.entities.query_one_mut::<&mut Transform>(pid) {
                tf.position = next_pos;
                tf.dirty = true;
            }
        }
    }
}
