//! Cat resting goals and synchronization of the actual pose, independent of the owner's order.
use super::ServerLevel;
use super::mob_ai::MetadataBroadcast;
use crate::core::{BlockPos, BlockStateTable, GameRegistries, Vec3};
use crate::entity::ai::MobGoal;
use crate::entity::components::CatState;
use crate::entity::{
    EntityId, EntityIdentity, GameMode, Leashable, MobMount, OpenMenuKind, PlayerState, Transform,
};
use crate::protocol::entity_data::EntityDataValue;
use crate::world::noise::LegacyRandomSource;

use crate::protocol::entity_data::DATA_TAME_FLAGS;
const LYING: u8 = 21;
const RELAXING: u8 = 22;

impl ServerLevel {
    pub(super) fn pet_can_follow(&self, id: EntityId) -> bool {
        self.tame_owner(id).is_some_and(|owner| {
            self.entities
                .player(owner)
                .is_some_and(|p| p.game_mode != GameMode::Spectator)
        }) && !self
            .entities
            .get_comp::<Leashable>(id)
            .is_some_and(|l| l.leashed_to.is_some())
            && !self
                .entities
                .get_comp::<MobMount>(id)
                .is_some_and(|m| m.vehicle_id.is_some())
    }

    pub(super) fn cat_metadata(&self, id: EntityId) -> Vec<(u8, EntityDataValue)> {
        let Some(cat) = self.entities.get_comp::<CatState>(id) else {
            return vec![];
        };
        let tame = self.mob_owner_uuid(id).flatten().is_some();
        vec![
            (
                DATA_TAME_FLAGS,
                EntityDataValue::Byte((cat.flags & 1) | if tame { 4 } else { 0 }),
            ),
            (LYING, EntityDataValue::Boolean(cat.lying)),
            (RELAXING, EntityDataValue::Boolean(cat.relaxing)),
        ]
    }

    pub(super) fn cat_bed_goal(&self, id: EntityId, dim: &str, pos: Vec3, running: bool) -> bool {
        let Some(owner) = self.tame_owner(id) else {
            return false;
        };
        let Some(bed) = self.entities.player(owner).and_then(|p| p.sleeping_pos) else {
            return false;
        };
        if !running
            && self
                .entity_position(owner)
                .is_none_or(|p| pos.distance_squared(p) > 100.)
        {
            return false;
        }
        let state = self.get_world_block_sync(dim, bed);
        if !GameRegistries::global()
            .block_name_from_state(state)
            .is_some_and(|n| n.ends_with("_bed"))
        {
            return false;
        }
        let goal = match BlockStateTable::global().get_property(state, "facing") {
            Some("north") => bed.offset(0, 0, 1),
            Some("south") => bed.offset(0, 0, -1),
            Some("west") => bed.offset(1, 0, 0),
            Some("east") => bed.offset(-1, 0, 0),
            _ => bed,
        };
        let occupied = self
            .entities
            .query::<(&EntityIdentity, &Transform, &CatState)>()
            .iter()
            .any(|(other, tf, cat)| {
                other.id != id
                    && other.dimension == dim
                    && (cat.lying || cat.relaxing)
                    && (tf.position.x - goal.x as f64 - 0.5).abs() < 2.8
                    && (tf.position.z - goal.z as f64 - 0.5).abs() < 2.8
                    && tf.position.y < goal.y as f64 + 3.
                    && tf.position.y + 0.7 > goal.y as f64 - 2.
            });
        if occupied {
            return false;
        }
        if let Some(mut cat) = self.entities.get_comp_mut::<CatState>(id) {
            cat.rest_target = Some(goal);
        }
        true
    }

    fn cat_support(&self, dim: &str, pos: BlockPos, lie: bool) -> bool {
        let state = self.get_world_block_sync(dim, pos);
        if state == 0 || self.get_world_block_sync(dim, pos.offset(0, 1, 0)) != 0 {
            return false;
        }
        let table = BlockStateTable::global();
        let Some(name) = GameRegistries::global().block_name_from_state(state) else {
            return false;
        };
        if name.ends_with("_bed") {
            return lie || !table.has_property(state, "part", "head");
        }
        if lie {
            return false;
        }
        match name.as_str() {
            "minecraft:furnace" => table.has_property(state, "lit", "true"),
            "minecraft:chest" => !self
                .entities
                .query::<(&EntityIdentity, &PlayerState)>()
                .iter()
                .any(|(ident, p)| {
                    ident.dimension == dim
                        && p.open_menu.as_ref().is_some_and(|menu| {
                            matches!(menu.kind, OpenMenuKind::Chest { pos: base, double_partner }
                        if base == pos || double_partner == Some(pos))
                        })
                }),
            _ => false,
        }
    }

    // Called after the overworld clock jumps to morning but before sleep timers reset.
    pub(super) fn cat_morning_gifts(&mut self, sleepers: &[EntityId]) {
        use crate::world::loot_table::LootTable;
        static GIFTS: std::sync::LazyLock<LootTable> = std::sync::LazyLock::new(|| {
            LootTable::from_json_str(include_str!(
            "../../../assets/vanilla/26.3/data/minecraft/loot_table/gameplay/cat_morning_gift.json"
        )).expect("valid cat gift table")
        });
        let cats: Vec<_> = self
            .entities
            .query::<(&EntityIdentity, &CatState)>()
            .iter()
            .filter(|(ident, cat)| {
                cat.rest_target.is_some() && ident.dimension == crate::world::DIM_OVERWORLD
            })
            .map(|(ident, _)| ident.id)
            .collect();
        for cat in cats {
            if !self.mob_is_goal_running(cat, MobGoal::CatRelaxOnOwner)
                || !self
                    .tame_owner(cat)
                    .is_some_and(|owner| sleepers.contains(&owner))
            {
                continue;
            }
            let holder = self
                .entities
                .get_comp::<Leashable>(cat)
                .and_then(|l| l.leashed_to)
                .unwrap_or(cat);
            let Some(base) = self.entity_position(holder).map(|p| p.block_pos()) else {
                continue;
            };
            let rng = self
                .target_random
                .get_or_insert_with(|| LegacyRandomSource::new(self.level_data.seed));
            if rng.next_f32() >= 0.7 {
                continue;
            }
            let dest = base.offset(
                rng.next_u32_bounded(11) as i32 - 5,
                rng.next_u32_bounded(5) as i32 - 2,
                rng.next_u32_bounded(11) as i32 - 5,
            );
            let seed = rng.next_i64() as u64;
            self.living_random_teleport(
                cat,
                Vec3::new(dest.x as f64, dest.y as f64, dest.z as f64),
                false,
            );
            let Some(tf) = self.entity_transform(cat) else {
                continue;
            };
            let pos = tf.position.block_pos();
            let yaw = f64::from(tf.yaw).to_radians();
            let drop = Vec3::new(
                pos.x as f64 - yaw.sin(),
                pos.y as f64,
                pos.z as f64 + yaw.cos(),
            );
            for stack in GIFTS.roll(seed) {
                self.spawn_item_entity_in(crate::world::DIM_OVERWORLD, stack, drop, 10);
            }
        }
    }

    pub(super) fn cat_block_goal(
        &self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        goal: MobGoal,
        running: bool,
        rng: &mut LegacyRandomSource,
    ) -> bool {
        let Some(mut cat) = self.entities.get_comp_mut::<CatState>(id) else {
            return false;
        };
        let lie = goal == MobGoal::CatLieOnBlock;
        if running {
            return (-cat.max_stay..=1200).contains(&cat.travel_ticks)
                && cat
                    .block_target
                    .is_some_and(|p| self.cat_support(dim, p, lie));
        }
        if lie && cat.lying {
            return false;
        }
        let delay = &mut cat.next_search[usize::from(!lie)];
        if *delay > 0 {
            *delay -= 1;
            return false;
        }
        *delay = if lie {
            40
        } else {
            (200 + rng.next_u32_bounded(200)).div_ceil(2)
        };
        // MoveToBlockGoal scans concentric rings in alternating positive/negative order.
        let heights: &[i32] = if lie {
            &[-2, 3, -3, 4, -4, 5, -5, 6, -6]
        } else {
            &[0, 1, -1]
        };
        let offsets = [0_i32, 1, -1, 2, -2, 3, -3, 4, -4, 5, -5, 6, -6, 7, -7];
        for &y in heights {
            for r in 0..8 {
                let ring = &offsets[..=2 * r];
                for &x in ring {
                    for &z in ring {
                        if x.abs().max(z.abs()) != r as i32 {
                            continue;
                        }
                        let p = pos.block_pos().offset(x, y - 1, z);
                        if self.cat_support(dim, p, lie) {
                            cat.block_target = Some(p);
                            cat.travel_ticks = 0;
                            let inner = rng.next_u32_bounded(1200);
                            cat.max_stay = 1200 + rng.next_u32_bounded(1200 + inner) as i32;
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    pub(super) fn cat_rest_step(
        &self,
        id: EntityId,
        pos: Vec3,
        full: bool,
        dim: &str,
        updates: &mut Vec<MetadataBroadcast>,
    ) -> Option<(BlockPos, f64)> {
        let tame = self.mob_owner_uuid(id).flatten().is_some();
        let sitting = self.mob_is_goal_running(id, MobGoal::SitWhenOrdered);
        let rest = self.mob_is_goal_running(id, MobGoal::CatRelaxOnOwner);
        let lie = self.mob_is_goal_running(id, MobGoal::CatLieOnBlock);
        let sit_block = self.mob_is_goal_running(id, MobGoal::CatSitOnBlock);
        let mut cat = self.entities.get_comp_mut::<CatState>(id)?;
        let old = (cat.flags, cat.lying, cat.relaxing);
        let mut goal = None;
        let mut pose = sitting;
        if !rest {
            cat.bed_ticks = 0;
            cat.rest_target = None;
            cat.lying = false;
            cat.relaxing = false;
        }
        if rest && let Some(target) = cat.rest_target {
            goal = Some((target.offset(0, 1, 0), 1.1));
            if full && let Some(owner) = self.tame_owner(id).and_then(|o| self.entity_position(o)) {
                if pos.distance_squared(owner) < 2.5 {
                    cat.bed_ticks = cat.bed_ticks.saturating_add(1);
                    cat.lying = cat.bed_ticks > 8;
                    cat.relaxing = !cat.lying;
                } else {
                    cat.lying = false;
                    cat.relaxing = false;
                }
            }
        } else if (lie || sit_block)
            && let Some(block) = cat.block_target
        {
            let feet = block.offset(0, 1, 0);
            let reached = pos.distance_squared(Vec3::new(
                feet.x as f64 + 0.5,
                feet.y as f64 + 0.5,
                feet.z as f64 + 0.5,
            )) < 1.;
            cat.travel_ticks += if reached { -1 } else { 1 };
            cat.lying = lie && reached;
            pose = sit_block && reached;
            goal = Some((feet, if lie { 1.1 } else { 0.8 }));
        }
        cat.flags = u8::from(pose) | if tame { 4 } else { 0 };
        let changed = old != (cat.flags, cat.lying, cat.relaxing);
        drop(cat);
        if changed {
            updates.push((dim.to_owned(), id, self.cat_metadata(id)));
        }
        goal
    }
}
