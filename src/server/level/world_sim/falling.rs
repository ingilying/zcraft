//! Gravity-affected falling block engine (Phase 8 Step 4).
//!
//! Converts unsupported `sand`, `red_sand`, `gravel`, `*_concrete_powder`, `anvil`, and
//! `dragon_egg` into `FallingBlock` entities that accelerate under gravity and land either
//! as blocks or as dropped items when hitting non-solid blocks (e.g. torches).

use uuid::Uuid;

use crate::core::{BlockPos, GameRegistries, Identifier, Vec3};
use crate::entity::{
    ActivationState, Collider, EntityIdentity, EntityKind, FallingBlockBundle, FallingBlockData,
    ItemStack, Transform, Velocity,
};
use crate::protocol::packets::{encode_add_entity_full, encode_remove_entities, ids};

use super::super::{OutboundPacket, ServerLevel};

/// Returns `true` if the block name is affected by gravity.
pub fn is_gravity_block(name: &str) -> bool {
    matches!(
        name,
        "minecraft:sand"
            | "minecraft:red_sand"
            | "minecraft:gravel"
            | "minecraft:anvil"
            | "minecraft:chipped_anvil"
            | "minecraft:damaged_anvil"
            | "minecraft:dragon_egg"
    ) || name.ends_with("_concrete_powder")
}

/// Returns `true` if a falling block can fall through the given block state.
pub fn can_fall_through(state_id: u32) -> bool {
    if state_id == 0 {
        return true;
    }
    let Some(name) = GameRegistries::global().block_name_from_state(state_id) else {
        return true;
    };
    matches!(
        name.as_str(),
        "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:water"
            | "minecraft:lava"
            | "minecraft:fire"
            | "minecraft:soul_fire"
            | "minecraft:short_grass"
            | "minecraft:tall_grass"
            | "minecraft:torch"
            | "minecraft:wall_torch"
            | "minecraft:soul_torch"
            | "minecraft:redstone_torch"
            | "minecraft:redstone_wire"
            | "minecraft:snow"
    )
}

impl ServerLevel {
    /// Checks if the block at `pos` is an unsupported gravity block and converts it into a
    /// `FallingBlock` entity if so.
    pub(super) async fn try_start_falling_block(&mut self, dim: &str, pos: BlockPos) -> bool {
        let state = self.get_world_block_sync(dim, pos);
        if state == 0 {
            return false;
        }
        let Some(name) = GameRegistries::global().block_name_from_state(state) else {
            return false;
        };
        if !is_gravity_block(&name) {
            return false;
        }
        let below = self.get_world_block_sync(dim, pos.offset(0, -1, 0));
        if !can_fall_through(below) {
            return false;
        }

        // Remove original block and spawn FallingBlock entity.
        self.set_world_block_in(dim, pos, 0).await;
        let eid = self
            .next_entity_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let regs = GameRegistries::global();
        let entity_type_id = Identifier::parse("minecraft:falling_block")
            .ok()
            .and_then(|id| regs.entity_types.id_of(&id))
            .unwrap_or(0);
        let spawn_pos = Vec3::new(
            f64::from(pos.x) + 0.5,
            f64::from(pos.y),
            f64::from(pos.z) + 0.5,
        );
        let uuid = Uuid::new_v4();
        self.entities.spawn_bundle(
            eid,
            uuid,
            FallingBlockBundle {
                identity: EntityIdentity {
                    id: eid,
                    uuid,
                    entity_type_id,
                    kind: EntityKind::FallingBlock,
                    dimension: dim.to_owned(),
                },
                transform: Transform::new(spawn_pos, 0.0, 0.0, false),
                velocity: Velocity::ZERO,
                collider: Collider::new(0.49, 0.98),
                activation: ActivationState::default(),
                falling_block: FallingBlockData {
                    block_state_id: state,
                    age_ticks: 0,
                },
            },
        );
        self.broadcast_in_dimension(
            dim,
            OutboundPacket::new(
                ids::PLAY_CB_ADD_ENTITY,
                encode_add_entity_full(
                    eid,
                    uuid,
                    entity_type_id as i32,
                    spawn_pos,
                    Vec3::ZERO,
                    0.0,
                    0.0,
                    0.0,
                    state as i32,
                ),
            ),
        );
        true
    }

    /// Ticks all active `FallingBlock` entities (gravity, landing, or torch-drop).
    pub(in crate::server::level) async fn tick_falling_blocks(&mut self) {
        let mut landed: Vec<(i32, String, BlockPos, u32, bool)> = Vec::new();

        {
            let dimensions = &self.dimensions;
            let fallback_chunks = &self.chunks;
            let (world, cmd, pending_despawns) = self.entities.split_mut();

            for (handle, (ident, tf, vel, fb)) in world.query_mut::<(
                hecs::Entity,
                (
                    &EntityIdentity,
                    &mut Transform,
                    &mut Velocity,
                    &mut FallingBlockData,
                ),
            )>() {
                self.profile
                    .count(crate::server::level::TickPhase::FallingBlocks, 1);
                let dim = &ident.dimension;
                let pos = tf.position;
                let new_vy = (vel.0.y - 0.04) * 0.98;
                let new_y = pos.y + new_vy;
                let new_pos = Vec3::new(pos.x, new_y, pos.z);
                let min_y = dimensions
                    .get(dim)
                    .map(|d| d.dimension_type.min_y)
                    .unwrap_or(-64);

                if new_y < f64::from(min_y - 16) || fb.age_ticks > 600 {
                    cmd.despawn(handle);
                    pending_despawns.push(ident.id);
                    landed.push((
                        ident.id,
                        dim.clone(),
                        new_pos.block_pos(),
                        fb.block_state_id,
                        true,
                    ));
                    continue;
                }

                let feet_bp = BlockPos::new(
                    new_pos.x.floor() as i32,
                    new_y.floor() as i32,
                    new_pos.z.floor() as i32,
                );
                let feet_state = super::block_sync_in(dimensions, fallback_chunks, dim, feet_bp);
                let below_bp = feet_bp.offset(0, -1, 0);
                let below_state = super::block_sync_in(dimensions, fallback_chunks, dim, below_bp);

                if !can_fall_through(feet_state) {
                    let land_bp = feet_bp.offset(0, 1, 0);
                    let land_existing =
                        super::block_sync_in(dimensions, fallback_chunks, dim, land_bp);
                    let drop_as_item = land_existing != 0
                        && !matches!(
                            GameRegistries::global()
                                .block_name_from_state(land_existing)
                                .as_deref(),
                            Some("minecraft:air" | "minecraft:water" | "minecraft:lava")
                        );
                    cmd.despawn(handle);
                    pending_despawns.push(ident.id);
                    landed.push((
                        ident.id,
                        dim.clone(),
                        land_bp,
                        fb.block_state_id,
                        drop_as_item,
                    ));
                } else if !can_fall_through(below_state) && (new_y - new_y.floor()) <= 0.15 {
                    let drop_as_item = feet_state != 0
                        && !matches!(
                            GameRegistries::global()
                                .block_name_from_state(feet_state)
                                .as_deref(),
                            Some("minecraft:air" | "minecraft:water" | "minecraft:lava")
                        );
                    cmd.despawn(handle);
                    pending_despawns.push(ident.id);
                    landed.push((
                        ident.id,
                        dim.clone(),
                        feet_bp,
                        fb.block_state_id,
                        drop_as_item,
                    ));
                } else {
                    tf.position = new_pos;
                    vel.0.y = new_vy;
                    tf.dirty = true;
                    fb.age_ticks += 1;
                }
            }
        }
        self.entities.flush_commands();

        for (eid, dim, land_bp, block_state_id, drop_as_item) in landed {
            self.broadcast_in_dimension(
                &dim,
                OutboundPacket::new(ids::PLAY_CB_REMOVE_ENTITIES, encode_remove_entities(&[eid])),
            );
            if drop_as_item {
                if let Some(name) = GameRegistries::global().block_name_from_state(block_state_id)
                    && let Some(stack) = ItemStack::from_name(&name, 1)
                {
                    let drop_pos = Vec3::new(
                        f64::from(land_bp.x) + 0.5,
                        f64::from(land_bp.y) + 0.5,
                        f64::from(land_bp.z) + 0.5,
                    );
                    self.spawn_item_entity_in(&dim, stack, drop_pos, 10);
                }
            } else {
                self.set_world_block_in(&dim, land_bp, block_state_id).await;
            }
        }
    }
}
