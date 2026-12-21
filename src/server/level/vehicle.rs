//! Rideable vehicles (boat, minecart, horse) and `SetPassengers (109)` / `MoveVehicle (58)` sync
//! (Phase 8 Step 11).

use uuid::Uuid;

use crate::core::{GameRegistries, Identifier, Vec3};
use crate::entity::{Entity, EntityId, EntityKind, Transform, VehicleData, VehicleKind};
use crate::protocol::packets::{
    encode_add_entity_full, encode_move_vehicle, encode_set_passengers, ids,
};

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
        let entity = Entity {
            id: eid,
            uuid,
            entity_type_id,
            kind: EntityKind::Vehicle,
            dimension: dim.to_owned(),
            transform: Transform::new(pos, 0.0, 0.0, true),
            velocity: Vec3::ZERO,
            half_width: 0.7,
            height: 0.6,
            living: None,
            player: None,
            item: None,
            mob: None,
            projectile: None,
            falling_block: None,
            primed_tnt: None,
            xp_orb: None,
            vehicle: Some(VehicleData {
                kind,
                passenger_id: None,
                left_paddle: false,
                right_paddle: false,
            }),
            dirty_transform: false,
            active: true,
            active_until_tick: 0,
            activation_dirty: true,
        };
        self.entities.insert(eid, entity);
        self.broadcast_in_dimension(
            dim,
            OutboundPacket::new(
                ids::PLAY_CB_ADD_ENTITY,
                encode_add_entity_full(
                    eid,
                    uuid,
                    entity_type_id as i32,
                    pos,
                    Vec3::ZERO,
                    0.0,
                    0.0,
                    0.0,
                    0,
                ),
            ),
        );
        eid
    }

    /// Mounts `player_id` onto `vehicle_id` and broadcasts `ClientboundSetPassengersPacket (109)`.
    pub fn mount_vehicle(&mut self, player_id: EntityId, vehicle_id: EntityId) -> bool {
        let Some((dim, vpos)) = self.entities.get(&vehicle_id).and_then(|e| {
            let v = e.vehicle.as_ref()?;
            if v.passenger_id.is_some() {
                return None;
            }
            Some((e.dimension.clone(), e.transform.position))
        }) else {
            return false;
        };
        if let Some(v) = self
            .entities
            .get_mut(&vehicle_id)
            .and_then(|e| e.vehicle.as_mut())
        {
            v.passenger_id = Some(player_id);
        }
        if let Some(pe) = self.entities.get_mut(&player_id) {
            pe.transform.position = vpos;
            pe.dirty_transform = true;
            if let Some(p) = pe.player.as_mut() {
                p.riding_vehicle_id = Some(vehicle_id);
            }
        }
        self.broadcast_in_dimension(
            &dim,
            OutboundPacket::new(
                ids::PLAY_CB_SET_PASSENGERS,
                encode_set_passengers(vehicle_id, &[player_id]),
            ),
        );
        true
    }

    /// Dismounts `player_id` from their current vehicle and broadcasts empty `SetPassengers (109)`.
    pub fn dismount_vehicle(&mut self, player_id: EntityId) {
        let Some(vehicle_id) = self
            .entities
            .get_mut(&player_id)
            .and_then(|e| e.player.as_mut())
            .and_then(|p| p.riding_vehicle_id.take())
        else {
            return;
        };
        let dim = self.entity_dimension(vehicle_id).to_owned();
        if let Some(v) = self
            .entities
            .get_mut(&vehicle_id)
            .and_then(|e| e.vehicle.as_mut())
        {
            v.passenger_id = None;
            v.left_paddle = false;
            v.right_paddle = false;
        }
        self.broadcast_in_dimension(
            &dim,
            OutboundPacket::new(
                ids::PLAY_CB_SET_PASSENGERS,
                encode_set_passengers(vehicle_id, &[]),
            ),
        );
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
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| p.riding_vehicle_id)
        else {
            return;
        };
        if let Some(ve) = self.entities.get_mut(&vehicle_id) {
            ve.transform.position = position;
            ve.transform.yaw = yaw;
            ve.transform.pitch = pitch;
            ve.transform.on_ground = on_ground;
            ve.dirty_transform = true;
        }
        if let Some(pe) = self.entities.get_mut(&entity_id) {
            pe.transform.position = position;
            pe.transform.yaw = yaw;
            pe.transform.pitch = pitch;
            pe.dirty_transform = true;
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
            .entities
            .get(&entity_id)
            .and_then(|e| e.player.as_ref())
            .and_then(|p| p.riding_vehicle_id)
        else {
            return;
        };
        if let Some(v) = self
            .entities
            .get_mut(&vehicle_id)
            .and_then(|e| e.vehicle.as_mut())
        {
            v.left_paddle = left;
            v.right_paddle = right;
        }
    }

    /// Ticks minecarts on rails (guided along rail shape and accelerated by powered rails).
    pub(super) fn tick_vehicles(&mut self) {
        let regs = GameRegistries::global();
        let table = crate::core::BlockStateTable::global();
        let minecart_ids: Vec<EntityId> = self
            .entities
            .values()
            .filter(|e| {
                e.vehicle
                    .as_ref()
                    .is_some_and(|v| v.kind == VehicleKind::Minecart)
            })
            .map(|e| e.id)
            .collect();

        for vid in minecart_ids {
            let Some((dim, pos, mut vel, passenger)) = self.entities.get(&vid).and_then(|e| {
                let v = e.vehicle.as_ref()?;
                Some((
                    e.dimension.clone(),
                    e.transform.position,
                    e.velocity,
                    v.passenger_id,
                ))
            }) else {
                continue;
            };
            let bp = pos.block_pos();
            let st = self.get_world_block_sync(&dim, bp);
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
            if let Some(ve) = self.entities.get_mut(&vid) {
                ve.transform.position = next_pos;
                ve.velocity = vel;
                ve.dirty_transform = true;
            }
            if let Some(pid) = passenger
                && let Some(pe) = self.entities.get_mut(&pid)
            {
                pe.transform.position = next_pos;
                pe.dirty_transform = true;
            }
        }
    }
}
