//! Strider temperature and item-based steering.
use super::{OutboundPacket, ServerLevel};
use crate::core::Vec3;
use crate::entity::{
    Collider, EntityId, ItemStack, MobMount,
    ai::STRIDER,
    components::StriderState,
    physics::{Fluid, body_fluid},
};
use crate::protocol::{
    entity_data::{EntityDataValue as Value, encode_set_entity_data},
    packets::ids,
};
use crate::world::{BlockPathTypeTable, noise::LegacyRandomSource, path_type::kind as pt};

pub(super) const BOOST: u8 = 18;
pub(super) const COLD: u8 = 19;
pub(super) fn lava(state: u32) -> bool {
    BlockPathTypeTable::global().type_id(state) == pt::LAVA
}

pub(super) fn eye(mut pos: Vec3, col: &Collider) -> Vec3 {
    pos.y += if col.height < 1. {
        0.4375
    } else {
        STRIDER.eye_height()
    };
    pos
}

/// Mob.setSpeed sets forward input to the movement speed. A rider instead
/// supplies unit forward input. Convert both to the velocity expected by
/// the shared friction integrator, which already applies the drag factor.
pub(super) fn ground_input(speed: f64) -> f64 {
    speed / super::mob_physics::input_scale(true, 0.6)
}

impl StriderState {
    pub(super) fn tick_ridden_speed(&mut self) -> f64 {
        if self.boost_total > 0 {
            if self.boost_time > self.boost_total {
                self.boost_total = 0;
                self.boost_time = 0;
            } else {
                self.boost_time += 1;
            }
        }

        let boost = if self.boost_total > 0 {
            1. + 1.15
                * (std::f64::consts::PI * f64::from(self.boost_time) / f64::from(self.boost_total))
                    .sin()
        } else {
            1.
        };
        self.speed() * if self.cold { 0.35 } else { 0.55 } * boost
    }
    pub(super) fn speed(&self) -> f64 {
        STRIDER.move_speed() * if self.cold { 0.66 } else { 1. }
    }
}

impl ServerLevel {
    pub fn strider_movement_speed(&self, id: EntityId) -> Option<f64> {
        self.entities
            .get_comp::<StriderState>(id)
            .map(|s| s.speed())
    }
    fn strider_data(&mut self, id: EntityId, index: u8, value: Value) {
        if let Ok(body) = encode_set_entity_data(id, &[(index, value)]) {
            self.broadcast_to_observers(
                &self.entity_dimension(id),
                id,
                false,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
            );
        }
    }
    pub(super) fn tick_strider(&mut self, id: EntityId, dim: &str, pos: Vec3, col: Collider) {
        let warm_mount = self
            .entities
            .get_comp::<MobMount>(id)
            .and_then(|m| m.vehicle_id)
            .is_some_and(|v| {
                self.entities
                    .get_comp::<StriderState>(v)
                    .is_some_and(|s| !s.cold)
            });
        let cold = !warm_mount
            && !lava(self.get_world_block_sync(dim, pos.block_pos()))
            && !lava(
                self.get_world_block_sync(dim, Vec3::new(pos.x, pos.y - 0.2, pos.z).block_pos()),
            )
            && !matches!(
                body_fluid(col.bounding_box(pos), |p| self.get_world_block_sync(dim, p)),
                Fluid::Lava(_)
            );
        if let Some(s) = self.entities.query_one_mut::<&mut StriderState>(id) {
            if s.cold != cold {
                s.cold = cold;
                self.strider_data(id, COLD, Value::Boolean(cold));
            }
        }
    }
    pub(super) fn boost_strider(&mut self, player: EntityId, slot: usize, survival: bool) {
        let Some(id) = self.with_player(player, |p| p.riding_vehicle_id).flatten() else {
            return;
        };
        let Some(s) = self.entities.query_one_mut::<&mut StriderState>(id) else {
            return;
        };
        if s.saddle.is_none() || s.boost_total != 0 {
            return;
        }
        let duration = 140
            + LegacyRandomSource::new(self.current_tick as i64 ^ i64::from(id))
                .next_u32_bounded(841);
        s.boost_total = duration;
        self.strider_data(id, BOOST, Value::VarInt(duration as i32));
        if survival {
            self.damage_inventory_slot(player, Some(slot), 1);
            if let Some(p) = self.entities.player_mut(player)
                && p.inventory.get(slot).is_empty()
            {
                p.inventory.set(
                    slot,
                    ItemStack::from_name("minecraft:fishing_rod", 1).unwrap(),
                );
                self.sync_inventory(player);
                self.broadcast_player_equipment(player);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strider_boost_peak_and_expiry_follow_item_based_steering() {
        let mut s = StriderState::default();
        let warm = s.tick_ridden_speed();
        assert!((warm - 0.175 * 0.55).abs() < 1e-9);
        s.cold = true;
        let cold = s.tick_ridden_speed();
        assert!((cold - 0.1155 * 0.35).abs() < 1e-9);
        s.boost_total = 140;
        for _ in 0..69 {
            s.tick_ridden_speed();
        }
        assert!((s.tick_ridden_speed() - cold * 2.15).abs() < 1e-9);
        for _ in 70..140 {
            s.tick_ridden_speed();
        }
        // Paper compares the previous tick count before incrementing it.
        assert!(s.tick_ridden_speed() < cold);
        assert_eq!(s.tick_ridden_speed(), cold);
        assert_eq!(s.boost_total, 0);
    }
}
