//! Gravity-affected falling block engine (Phase 8 Step 4).
//!
//! Converts unsupported `sand`, `red_sand`, `gravel`, `*_concrete_powder`, `anvil`, and
//! `dragon_egg` into `FallingBlock` entities that accelerate under gravity and land either
//! as blocks or as dropped items when hitting non-solid blocks (e.g. torches).

use uuid::Uuid;

use crate::core::{BlockPos, GameRegistries, Identifier, Vec3};
use crate::entity::{Entity, EntityKind, FallingBlockData, ItemStack, Transform};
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
        let entity = Entity {
            id: eid,
            uuid,
            entity_type_id,
            kind: EntityKind::FallingBlock,
            dimension: dim.to_owned(),
            transform: Transform::new(spawn_pos, 0.0, 0.0, false),
            velocity: Vec3::ZERO,
            half_width: 0.49,
            height: 0.98,
            living: None,
            player: None,
            item: None,
            mob: None,
            projectile: None,
            falling_block: Some(FallingBlockData {
                block_state_id: state,
                age_ticks: 0,
            }),
            primed_tnt: None,
            xp_orb: None,
            vehicle: None,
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
        let fb_ids: Vec<i32> = self
            .entities
            .values()
            .filter(|e| e.kind == EntityKind::FallingBlock)
            .map(|e| e.id)
            .collect();

        let mut landed: Vec<(i32, String, BlockPos, u32, bool)> = Vec::new();

        for eid in fb_ids {
            let Some((dim, pos, vy, block_state_id, age)) = self.entities.get(&eid).and_then(|e| {
                let fb = e.falling_block.as_ref()?;
                Some((
                    e.dimension.clone(),
                    e.transform.position,
                    e.velocity.y,
                    fb.block_state_id,
                    fb.age_ticks,
                ))
            }) else {
                continue;
            };
            let new_vy = (vy - 0.04) * 0.98;
            let new_y = pos.y + new_vy;
            let new_pos = Vec3::new(pos.x, new_y, pos.z);
            let min_y = self
                .dimensions
                .get(&dim)
                .map(|d| d.dimension_type.min_y)
                .unwrap_or(-64);

            if new_y < f64::from(min_y - 16) || age > 600 {
                landed.push((eid, dim, new_pos.block_pos(), block_state_id, true));
                continue;
            }

            let feet_bp = BlockPos::new(
                new_pos.x.floor() as i32,
                new_y.floor() as i32,
                new_pos.z.floor() as i32,
            );
            let feet_state = self.get_world_block_sync(&dim, feet_bp);
            let below_bp = feet_bp.offset(0, -1, 0);
            let below_state = self.get_world_block_sync(&dim, below_bp);

            if !can_fall_through(feet_state) {
                let land_bp = feet_bp.offset(0, 1, 0);
                let land_existing = self.get_world_block_sync(&dim, land_bp);
                let drop_as_item = land_existing != 0
                    && !matches!(
                        GameRegistries::global()
                            .block_name_from_state(land_existing)
                            .as_deref(),
                        Some("minecraft:air" | "minecraft:water" | "minecraft:lava")
                    );
                landed.push((eid, dim, land_bp, block_state_id, drop_as_item));
            } else if !can_fall_through(below_state) && (new_y - new_y.floor()) <= 0.15 {
                let drop_as_item = feet_state != 0
                    && !matches!(
                        GameRegistries::global()
                            .block_name_from_state(feet_state)
                            .as_deref(),
                        Some("minecraft:air" | "minecraft:water" | "minecraft:lava")
                    );
                landed.push((eid, dim, feet_bp, block_state_id, drop_as_item));
            } else if let Some(e) = self.entities.get_mut(&eid) {
                e.transform.position = new_pos;
                e.velocity.y = new_vy;
                e.dirty_transform = true;
                if let Some(fb) = e.falling_block.as_mut() {
                    fb.age_ticks += 1;
                }
            }
        }

        for (eid, dim, land_bp, block_state_id, drop_as_item) in landed {
            self.entities.remove(&eid);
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
