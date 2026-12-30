//! Bat.customServerAiStep uses a transient block target, independent of navigation.
use super::mob_ai::mob_has_line_of_sight_cached;
use super::systems::mob_ai::Perception;
use super::world_sim::OwnedChunkReadCache;
use super::{OutboundPacket, ServerLevel};
use crate::core::{BlockPos, GameRegistries, Vec3};
use crate::entity::ai::{MobControls, wrap_degrees};
use crate::entity::components::BatState;
use crate::entity::{EntityId, MobKind, MoveIntent, Transform, Velocity};
use crate::protocol::entity_data::{DATA_BAT_FLAGS, EntityDataValue, encode_set_entity_data};
use crate::protocol::packets::{encode_level_event, ids};
use crate::world::BlockLightTable;
use crate::world::noise::LegacyRandomSource;

impl ServerLevel {
    pub(super) fn set_bat_resting(
        &mut self,
        id: EntityId,
        resting: bool,
        liftoff: Option<BlockPos>,
    ) {
        let Some(mut bat) = self.entities.get_comp_mut::<BatState>(id) else {
            return;
        };
        if bat.resting() == resting {
            return;
        }
        bat.flags = (bat.flags & !1) | u8::from(resting);
        let entry = (DATA_BAT_FLAGS, EntityDataValue::Byte(bat.flags));
        let silent = bat.silent;
        drop(bat);
        let dim = self.entity_dimension(id);
        if let Ok(body) = encode_set_entity_data(id, &[entry]) {
            self.broadcast_to_observers(
                &dim,
                id,
                false,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
            );
        }
        if !silent && let Some(pos) = liftoff {
            self.broadcast_to_observers(
                &dim,
                id,
                false,
                OutboundPacket::new(
                    ids::PLAY_CB_LEVEL_EVENT,
                    encode_level_event(1025, pos, 0, false),
                ),
            );
        }
    }

    pub(super) fn tick_bat(
        &mut self,
        id: EntityId,
        pos: Vec3,
        dim: &str,
        perception: &Perception,
        cache: &mut OwnedChunkReadCache,
        rng: &mut LegacyRandomSource,
    ) {
        let Some(bat) = self.entities.get_comp::<BatState>(id).map(|b| *b) else {
            return;
        };
        let feet = pos.block_pos();
        let ceiling =
            BlockLightTable::global().is_redstone_conductor(cache.get_block(feet.offset(0, 1, 0)));
        if bat.resting() {
            if ceiling {
                if rng.next_u32_bounded(200) == 0
                    && let Some(mut controls) = self.entities.get_comp_mut::<MobControls>(id)
                {
                    controls.head_yaw = rng.next_u32_bounded(360) as f32;
                }
                let eye = self.target_eye(id, pos);
                let visible = perception.players.get(dim).and_then(|grid| {
                    grid.nearest_matching(MobKind::Bat, pos, pos, 4., |player, to| {
                        mob_has_line_of_sight_cached(cache, eye, self.target_eye(player, to))
                    })
                });
                if visible.is_none() {
                    return;
                }
            }
            self.set_bat_resting(id, false, Some(feet));
            return;
        }

        let target = bat
            .target
            .filter(|p| {
                if !cache.contains_height(p.offset(0, -1, 0)) {
                    return false;
                }
                let state = cache.get_block(*p);
                state == 0
                    || matches!(
                        GameRegistries::global()
                            .block_name_from_state(state)
                            .as_deref(),
                        Some("minecraft:cave_air" | "minecraft:void_air")
                    )
            })
            .filter(|p| {
                let center = Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5);
                rng.next_u32_bounded(30) != 0 && pos.distance_squared(center) >= 4.
            })
            .unwrap_or_else(|| {
                feet.offset(
                    rng.next_u32_bounded(7) as i32 - rng.next_u32_bounded(7) as i32,
                    rng.next_u32_bounded(6) as i32 - 2,
                    rng.next_u32_bounded(7) as i32 - rng.next_u32_bounded(7) as i32,
                )
            });
        if let Some((state, velocity, tf, intent)) = self.entities.query_one_mut::<(
            &mut BatState,
            &mut Velocity,
            &mut Transform,
            &mut MoveIntent,
        )>(id)
        {
            state.target = Some(target);
            let steer = |v: f64, delta: f64, speed: f64| {
                let desired = if delta == 0. {
                    0.
                } else {
                    speed.copysign(delta)
                };
                v + (desired - v) * f64::from(0.1_f32)
            };
            let v = &mut velocity.0;
            v.x = steer(v.x, target.x as f64 + 0.5 - pos.x, 0.5);
            v.y = steer(v.y, target.y as f64 + 0.1 - pos.y, f64::from(0.7_f32));
            v.z = steer(v.z, target.z as f64 + 0.5 - pos.z, 0.5);
            tf.yaw += wrap_degrees(v.z.atan2(v.x).to_degrees() as f32 - 90. - tf.yaw);
            let (sin, cos) = f64::from(tf.yaw).to_radians().sin_cos();
            intent.velocity = Vec3::new(-sin * 0.49, 0., cos * 0.49);
        }
        if rng.next_u32_bounded(100) == 0 && ceiling {
            self.set_bat_resting(id, true, None);
        }
    }
}
