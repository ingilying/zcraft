//! Zombie-specific block targets, door progress and spear engagement.
use super::{
    ServerLevel,
    brain_ai::{is_bed_block, is_bell_block, is_workstation_block},
};
use crate::core::{BlockPos, ChunkPos, GameRegistries, Vec3};
use crate::entity::{
    EntityId, HandEquipment, MemoryModuleType, MemoryValue, MobBrain, MobKind,
    ai::MobGoal,
    components::{SpearEngagement, ZombieGoals},
};
use crate::world::{BlockPathTypeTable, path_type::kind as pt};

#[derive(Default, Clone, Copy)]
pub(super) struct ZombieInputs {
    pub door: Option<BlockPos>,
    pub egg: Option<BlockPos>,
    pub home: Option<BlockPos>,
    pub spear: Option<Spear>,
    pub spear_done: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Spear {
    delay: u16,
    duration: u16,
    multiplier: f32,
}

fn center(p: BlockPos) -> Vec3 {
    Vec3::new(p.x as f64 + 0.5, p.y as f64, p.z as f64 + 0.5)
}

fn spear(hand: &HandEquipment) -> Option<Spear> {
    if hand.main_hand.is_empty() {
        return None;
    }
    let name = GameRegistries::global()
        .items
        .get_key_by_id(hand.main_hand.item_id)?;
    // Items.java, converted to ticks by Item.Properties.spear.
    let (delay, duration, multiplier) = match name.path() {
        "wooden_spear" => (15, 300, 0.7),
        "stone_spear" => (14, 275, 0.82),
        "copper_spear" => (13, 250, 0.82),
        "iron_spear" => (12, 225, 0.95),
        "golden_spear" => (14, 275, 0.7),
        "diamond_spear" => (10, 200, 1.075),
        "netherite_spear" => (8, 175, 1.2),
        _ => return None,
    };
    Some(Spear {
        delay,
        duration,
        multiplier,
    })
}

impl ServerLevel {
    fn egg_clear(&self, dim: &str, p: BlockPos) -> bool {
        GameRegistries::global().block_name_static_from_state(self.get_world_block_sync(dim, p))
            == Some("minecraft:turtle_egg")
            && (1..=2).all(|dy| self.get_world_block_sync(dim, p.offset(0, dy, 0)) == 0)
    }

    // Skip sections without egg states and never generate chunks for AI.
    fn nearest_egg(&self, dim: &str, origin: BlockPos) -> Option<BlockPos> {
        let (start, count, _) =
            GameRegistries::global().block_state_range("minecraft:turtle_egg")?;
        let eggs = start..start + count;
        let chunks = self.chunks_for_dimension(dim);
        let mut best = None;
        let mut dist = i32::MAX;
        for cx in (origin.x - 23) >> 4..=(origin.x + 23) >> 4 {
            for cz in (origin.z - 23) >> 4..=(origin.z + 23) >> 4 {
                let Some(handle) = chunks.get_loaded_sync(ChunkPos::new(cx, cz)) else {
                    continue;
                };
                let chunk = handle.read().expect("chunk lock poisoned");
                for (i, section) in chunk.sections().iter().enumerate() {
                    let base = chunk.min_y() + 16 * i as i32;
                    if base > origin.y + 2
                        || base + 15 < origin.y - 3
                        || !section.blocks().maybe_has(|v| eggs.contains(&v))
                    {
                        continue;
                    }
                    for y in (origin.y - 3).max(base)..=(origin.y + 2).min(base + 15) {
                        for x in 0..16 {
                            for z in 0..16 {
                                if !eggs.contains(&section.get_block(x, (y - base) as usize, z)) {
                                    continue;
                                }
                                let p = BlockPos::new(cx * 16 + x as i32, y, cz * 16 + z as i32);
                                let dx = (origin.x - p.x).abs();
                                let dz = (origin.z - p.z).abs();
                                let d = dx * dx + dz * dz + (origin.y - y).pow(2);
                                if dx < 24
                                    && dz < 24
                                    && d < dist
                                    && (1..=2).all(|dy| chunk.get_block(x, y + dy, z) == 0)
                                {
                                    best = Some(p);
                                    dist = d;
                                }
                            }
                        }
                    }
                }
            }
        }
        best
    }

    fn closed_wooden_door(&self, dim: &str, p: BlockPos) -> bool {
        BlockPathTypeTable::global().type_id(self.get_world_block_sync(dim, p))
            == pt::DOOR_WOOD_CLOSED
    }

    pub(super) fn door_rules_allow(&self, dim: &str) -> bool {
        let difficulty = self.level_data.difficulty;
        self.level_data.mob_griefing
            && self
                .dimensions
                .get(dim)
                .and_then(|d| d.runtime.zombie_door_breaking_difficulties.as_ref())
                .map_or(difficulty == 3, |list| list.contains(&difficulty))
    }

    pub(super) fn door_goal_enabled(nav: &crate::entity::MobNavigation) -> bool {
        crate::entity::ai::mob_goal_definitions(MobKind::Zombie)
            .iter()
            .any(|def| {
                def.goal == MobGoal::BreakDoor && nav.removed_goal_slots & (1u16 << def.slot) == 0
            })
    }

    pub(super) fn zombie_can_plan_doors(&self, id: EntityId, dim: &str) -> bool {
        self.entities
            .get_comp::<ZombieGoals>(id)
            .is_some_and(|z| z.can_break_doors)
            && self.door_rules_allow(dim)
            && self
                .entities
                .get_comp::<crate::entity::MobNavigation>(id)
                .is_some_and(|nav| Self::door_goal_enabled(&nav))
    }

    pub(super) fn zombie_inputs(
        &self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        target: Option<Vec3>,
        night: bool,
        full: bool,
    ) -> ZombieInputs {
        let Some(mut z) = self.entities.get_comp_mut::<ZombieGoals>(id) else {
            return ZombieInputs::default();
        };
        let mut out = ZombieInputs {
            door: z.door,
            egg: z.egg,
            home: z.home,
            spear_done: z.spear.done,
            spear: self
                .entities
                .get_comp::<HandEquipment>(id)
                .and_then(|h| spear(&h)),
        };
        if !full {
            return out;
        }
        let rules = self.dimensions.get(dim).map(|d| &d.runtime);
        let bp = pos.block_pos();
        out.door = None;
        if z.can_break_doors
            && self.door_rules_allow(dim)
            && (target.is_some() || z.home.is_some() || z.egg.is_some())
        {
            out.door = z.door.filter(|&p| {
                pos.distance_squared(center(p)) < 4. && self.closed_wooden_door(dim, p)
            });
            if out.door.is_none()
                && let Some(nav) = self.entities.get_comp::<crate::entity::MobNavigation>(id)
            {
                out.door = nav
                    .path
                    .iter()
                    .skip(nav.path_index)
                    .take(2)
                    .copied()
                    .find(|&p| {
                        pos.distance_squared(center(p)) < 4. && self.closed_wooden_door(dim, p)
                    });
            }
            if out.door.is_none()
                && let Some(t) = target
            {
                out.door = [(1, 0), (-1, 0), (0, 1), (0, -1)]
                    .into_iter()
                    .map(|(x, z)| bp.offset(x, 0, z))
                    .find(|&p| {
                        self.closed_wooden_door(dim, p)
                            && center(p).distance_squared(t) < pos.distance_squared(t)
                    });
            }
        }
        out.egg = None;
        if target.is_none()
            && self.level_data.mob_griefing
            && rules
                .and_then(|r| r.zombies_target_turtle_eggs)
                .unwrap_or(true)
        {
            out.egg = z.egg.filter(|&p| self.egg_clear(dim, p));
            if out.egg.is_none() {
                if z.scan_delay == 0 {
                    out.egg = self.nearest_egg(dim, bp);
                    z.scan_delay = if out.egg.is_some() {
                        10
                    } else {
                        100 + (id as u16 % 100)
                    };
                } else {
                    z.scan_delay -= 1;
                }
            }
        }
        out.home = None;
        if night && target.is_none() && out.egg.is_none() {
            if let Some(p) = z.home
                && pos.distance_squared(center(p)) <= 16.
            {
                z.visited.rotate_right(1);
                z.visited[0] = Some(p);
            }
            let mut residents = self.entities.query::<(
                &crate::entity::EntityIdentity,
                &crate::entity::MobCore,
                &crate::entity::LivingStats,
                &MobBrain,
            )>();
            out.home = residents
                .iter()
                .filter(|(ident, core, living, _)| {
                    ident.dimension == dim && core.mob_kind == MobKind::Villager && !living.dead
                })
                .flat_map(|(_, _, _, brain)| {
                    [
                        MemoryModuleType::Home,
                        MemoryModuleType::JobSite,
                        MemoryModuleType::MeetingPoint,
                    ]
                    .into_iter()
                    .filter_map(move |key| {
                        let MemoryValue::GlobalPos(poi) = brain.get_memory(key)? else {
                            return None;
                        };
                        (poi.dimension == dim).then_some((key, poi.pos))
                    })
                })
                .filter_map(|(key, p)| {
                    let d = pos.distance_squared(center(p));
                    if d <= 16. || d > 32. * 32. || z.visited.contains(&Some(p)) {
                        return None;
                    }
                    let block = self.get_world_block_sync(dim, p);
                    let valid = match key {
                        MemoryModuleType::Home => is_bed_block(block),
                        MemoryModuleType::JobSite => is_workstation_block(block),
                        MemoryModuleType::MeetingPoint => is_bell_block(block),
                        _ => false,
                    };
                    valid.then_some((p, d))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|e| e.0);
        }
        out
    }

    pub(super) async fn zombie_blocks(
        &mut self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        input: ZombieInputs,
    ) -> Option<(BlockPos, i32)> {
        let door = input
            .door
            .filter(|&p| {
                self.door_rules_allow(dim)
                    && self.closed_wooden_door(dim, p)
                    && pos.distance_squared(center(p)) < 4.
            })
            .filter(|_| self.mob_is_goal_running(id, MobGoal::BreakDoor));
        let egg = input
            .egg
            .filter(|_| self.mob_is_goal_running(id, MobGoal::AttackTurtleEgg));
        let home = input
            .home
            .filter(|_| self.mob_is_goal_running(id, MobGoal::MoveThroughVillage));
        let old = self.entities.get_comp::<ZombieGoals>(id).map(|z| *z)?;
        if old.door != door
            && let Some(p) = old.door
        {
            self.broadcast_destruction(dim, p, id, 255);
        }
        let mut ticks = if old.door == door { old.door_ticks } else { 0 };
        let mut eat = if old.egg == egg { old.egg_ticks } else { 0 };
        if let Some(p) = door
            && self.closed_wooden_door(dim, p)
            && self.level_data.mob_griefing
        {
            ticks += 1;
            if ticks == 240 {
                self.broadcast_destruction(dim, p, id, 255);
                self.set_world_block_in(dim, p, 0).await;
                let above = p.offset(0, 1, 0);
                if self.closed_wooden_door(dim, above) {
                    self.set_world_block_in(dim, above, 0).await;
                }
            } else if ticks == 1 || ticks.is_multiple_of(24) {
                self.broadcast_destruction(dim, p, id, (ticks / 24) as u8);
            }
        }
        // MoveToBlockGoal accepts within 1.14 blocks; zcraft path reach stops adjacent
        // to the egg, so measure from the egg's own column at feet height.
        let mut destination = egg.map(|p| (p.offset(0, 1, 0), 1)).or(home.map(|p| (p, 0)));
        if let Some(p) = egg
            && pos.distance_squared(Vec3::new(p.x as f64 + 0.5, p.y as f64, p.z as f64 + 0.5))
                < 1.14 * 1.14
            && self.egg_clear(dim, p)
            && self.level_data.mob_griefing
        {
            destination = None;
            if eat > 60 {
                self.set_world_block_in(dim, p, 0).await;
            } else if let Some(v) = self
                .entities
                .query_one_mut::<&mut crate::entity::Velocity>(id)
            {
                v.y = if eat.is_multiple_of(2) { -0.3 } else { 0.3 };
            }
            eat += 1;
        }
        let z = self.entities.query_one_mut::<&mut ZombieGoals>(id)?;
        z.door = door;
        z.door_ticks = ticks;
        z.egg = egg;
        z.egg_ticks = eat;
        z.home = home;
        if !self.mob_is_goal_running(id, MobGoal::SpearUse) {
            let z = self.entities.query_one_mut::<&mut ZombieGoals>(id)?;
            z.spear = Default::default();
        }
        destination
    }

    pub(super) fn spear_step(
        &mut self,
        id: EntityId,
        target: EntityId,
        weapon: Spear,
        full: bool,
        visible: bool,
        mut away: impl FnMut((f64, f64)) -> Option<BlockPos>,
    ) -> (Option<BlockPos>, Option<f32>) {
        let (Some(pos), Some(to)) = (self.entities.position(id), self.entities.position(target))
        else {
            return (None, None);
        };
        let distance = pos.distance_squared(to).sqrt();
        let project = |entity| {
            self.entity_velocity(entity).map_or(0., |v| {
                (v.x * (to.x - pos.x) + v.y * (to.y - pos.y) + v.z * (to.z - pos.z)) * 20.
                    / distance.max(0.001)
            })
        };
        let speed = (project(id) - project(target)).max(0.);
        let Some((z, nav)) = self
            .entities
            .query_one_mut::<(&mut ZombieGoals, &mut crate::entity::MobNavigation)>(id)
        else {
            return (None, None);
        };
        let state = &mut z.spear;
        if state.done || (state.passes == 0 && (!full || distance > 10.)) {
            return (None, None);
        }
        let duration = weapon.delay + weapon.duration;
        if full {
            let path_done = nav.is_done() && !nav.delayed_recompute;
            if state.advance(duration) {
                state.retreat = away(((9. - distance).max(0.), (11. - distance).max(1.)));
            } else if state.retreat.is_some() && path_done {
                state.retreat = None;
                state.done = state.fleeing > 0;
            } else if state.retreat.is_none() && distance < 2. {
                state.retreat = away((6. - distance, 7. - distance));
            }
            if state.done {
                state.retreat = None;
                nav.stop();
            }
        }
        // KineticWeapon checks contacts on every item-use tick. Goal counters
        // advance only on full selector passes and can end the charge earlier.
        if state.fleeing == 0 {
            state.use_ticks += 1;
        }
        let hit = (state.fleeing == 0
            && visible
            && (2.0..=4.5).contains(&distance)
            && (weapon.delay..=duration).contains(&state.use_ticks)
            && speed >= f64::from(4.6_f32) * f64::from(0.2_f32))
        .then(|| {
            MobKind::Zombie.attack_damage() + (speed * f64::from(weapon.multiplier)).floor() as f32
        });
        (state.retreat, hit)
    }
}

impl SpearEngagement {
    /// Returns true exactly once, on the pass switching from charge to escape.
    fn advance(&mut self, duration: u16) -> bool {
        let mut start = false;
        if self.fleeing == 0 {
            self.passes += 1;
            if self.passes >= duration.div_ceil(2) {
                self.fleeing = 1;
                start = true;
            }
        }
        if self.fleeing > 0 {
            self.fleeing += 1;
            self.done = self.fleeing > 100_u8.div_ceil(2);
        }
        start
    }
}

#[test]
fn spear_counters_replay_patched_paper() {
    for row in include_str!("../../../tests/fixtures/ai/spear.txt").lines() {
        let mut numbers = row.split_whitespace().map(|n| n.parse::<u16>().unwrap());
        let duration = numbers.next().unwrap();
        let charge = numbers.next().unwrap();
        let fleeing = numbers.next().unwrap();
        let mut state = SpearEngagement::default();
        for pass in 1..=charge + fleeing - 1 {
            assert_eq!(state.advance(duration), pass == charge, "{row} pass {pass}");
            assert_eq!(
                state.done,
                pass == charge + fleeing - 1,
                "{row} pass {pass}"
            );
        }
    }
}

impl ServerLevel {
    /// ConversionTracker counts from zero on first spawn and from -1 after leaving water.
    pub(super) fn tick_zombie_conversion(
        &mut self,
        id: EntityId,
        dim: &str,
        submerged: bool,
        updates: &mut Vec<super::mob_ai::MetadataBroadcast>,
    ) -> bool {
        use crate::entity::{Ageable, Collider, LivingStats, MobCore, Transform, Velocity};
        use crate::protocol::entity_data::{DATA_ZOMBIE_DROWNED_CONVERSION, EntityDataValue};
        let Some(z) = self.entities.query_one_mut::<&mut ZombieGoals>(id) else {
            return false;
        };
        let was = z.conversion.is_some();
        if !submerged {
            z.in_water_time = -1;
            z.conversion = None;
        } else if let Some(t) = z.conversion.as_mut() {
            *t -= 1;
        } else {
            z.in_water_time += 1;
            if z.in_water_time >= 600 {
                z.conversion = Some(300);
            }
        }
        if was != z.conversion.is_some() {
            updates.push((
                dim.to_owned(),
                id,
                vec![(
                    DATA_ZOMBIE_DROWNED_CONVERSION,
                    EntityDataValue::Boolean(!was),
                )],
            ));
        }
        if z.conversion != Some(-1) {
            return false;
        }
        let (tf, vel, baby, hand, persistent, aware) = {
            let mut q = self.entities.query_one::<(
                &Transform,
                &Velocity,
                &Ageable,
                Option<&HandEquipment>,
                &MobCore,
                &LivingStats,
            )>(id);
            let Ok((tf, vel, age, hand, core, living)) = q.get() else {
                return false;
            };
            if living.dead {
                return false;
            }
            (
                *tf,
                *vel,
                age.is_baby,
                hand.cloned(),
                core.persistence_required,
                core.aware,
            )
        };
        let head = self
            .entities
            .get_comp::<crate::entity::components::HeadEquipment>(id)
            .map(|h| (*h).clone());
        self.entities.despawn(id);
        self.untrack_and_notify_removed(dim, &[id]);
        self.insert_mob(dim, MobKind::Drowned, tf.position, |builder| {
            if let Some(head) = head {
                builder.add(head);
            }
            builder.add(tf);
            builder.add(vel);
            if let Some(hand) = hand {
                builder.add(hand);
            }
            if let Some(age) = builder.get_mut::<&mut Ageable>() {
                age.is_baby = baby;
            }
            builder.add(Collider::for_mob(MobKind::Drowned, baby));
            if let Some(core) = builder.get_mut::<&mut MobCore>() {
                core.persistence_required = persistent;
                core.aware = aware;
            }
        });
        self.broadcast_chunk_in_dimension(
            dim,
            tf.position.block_pos().chunk_pos(),
            super::OutboundPacket::new(
                crate::protocol::packets::ids::PLAY_CB_LEVEL_EVENT,
                crate::protocol::packets::encode_level_event(
                    1040,
                    tf.position.block_pos(),
                    0,
                    false,
                ),
            ),
        );
        true
    }
}
