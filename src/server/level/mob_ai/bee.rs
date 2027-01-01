use super::*;
use crate::nbt::{NbtCompound, NbtTag};
use crate::world::block_entity::BlockEntity;

fn center(p: BlockPos) -> Vec3 {
    Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5)
}
fn hive(state: u32) -> bool {
    matches!(
        GameRegistries::global().block_name_static_from_state(state),
        Some("minecraft:bee_nest" | "minecraft:beehive")
    )
}
fn flower(state: u32) -> bool {
    GameRegistries::global()
        .block_name_static_from_state(state)
        .is_some_and(|n| {
            crate::core::TagRegistry::global().has_block_tag("minecraft:bee_attractive", n)
        })
}
impl ServerLevel {
    fn hive_available(&self, dim: &str, p: BlockPos) -> bool {
        let Some(handle) = self
            .chunks_for_dimension(dim)
            .get_loaded_sync(p.chunk_pos())
        else {
            return false;
        };
        let chunk = handle.read().expect("chunk lock poisoned");
        !matches!(chunk.block_entity(p),Some(BlockEntity::Beehive{bees}) if bees.len()>=3)
    }
    fn hive_safe(&self, dim: &str, p: BlockPos) -> bool {
        (-1..=1).all(|x| {
            (-1..=1).all(|y| {
                (-1..=1).all(|z| {
                    !matches!(
                        GameRegistries::global().block_name_static_from_state(
                            self.get_world_block_sync(dim, p.offset(x, y, z))
                        ),
                        Some("minecraft:fire" | "minecraft:soul_fire")
                    )
                })
            })
        })
    }
    pub(super) fn bee_can_use(
        &self,
        i: &ActionGoalInputs<'_>,
        goal: MobGoal,
        running: bool,
        rng: &mut LegacyRandomSource,
    ) -> bool {
        let Some(mut b) = self.entities.get_comp_mut::<BeeState>(i.mob_id) else {
            return false;
        };
        if i.has_target {
            return false;
        }
        let valid = |p| center(p).distance_squared(i.pos) < 48. * 48.;
        let home = b.stay_out <= 0
            && !b.stung
            && (b.nectar || b.ticks > 3600 || !i.bright || self.level_data.raining)
            && b.pollination == 0;
        match goal {
            MobGoal::ValidateHive => {
                !running
                    && b.hive
                        .is_some_and(|p| !valid(p) || !hive(self.get_world_block_sync(i.dim, p)))
            }
            MobGoal::ValidateFlower => {
                !running
                    && b.flower
                        .is_some_and(|p| !valid(p) || !flower(self.get_world_block_sync(i.dim, p)))
            }
            MobGoal::EnterHive => {
                home && b.hive.is_some_and(|p| {
                    center(p).distance_squared(i.pos) < 4. && self.hive_safe(i.dim, p)
                })
            }
            MobGoal::LocateHive => !running && home && b.hive.is_none() && b.locate_delay == 0,
            MobGoal::GoToHive => {
                home && b.hive.is_some_and(|p| {
                    center(p).distance_squared(i.pos) >= 4. && self.hive_safe(i.dim, p)
                })
            }
            MobGoal::GoToFlower => {
                !home
                    && !b.nectar
                    && b.ticks > 600
                    && b.flower
                        .is_some_and(|p| center(p).distance_squared(i.pos) > 4.)
            }
            MobGoal::GrowCrop => {
                b.nectar && b.crops < 10 && b.hive.is_some() && rng.next_f32() >= 0.3
            }
            MobGoal::Pollinate => {
                if b.nectar || self.level_data.raining || i.in_water {
                    return false;
                }
                if running {
                    return b
                        .flower
                        .is_some_and(|p| flower(self.get_world_block_sync(i.dim, p)));
                }
                if b.flower_delay > 0 {
                    return false;
                }
                b.flower_delay = 20 + rng.next_u32_bounded(41) as u16;
                let mut cache = OwnedChunkReadCache::new(self.chunks_for_dimension(i.dim));
                let found = super::super::zombie_ai::move_to_block_find_nearest(
                    i.pos.block_pos(),
                    5,
                    3,
                    0,
                    |p| flower(cache.get_block(p)) && cache.get_block(p.offset(0, 1, 0)) == 0,
                );
                if let Some(p) = found {
                    b.flower = Some(p);
                }
                found.is_some()
            }
            MobGoal::BeeWander => {
                if running {
                    return self.active_block_goal(i.mob_id).is_some();
                }
                if rng.next_u32_bounded(10) != 0 {
                    return false;
                }
                let p = i.pos.block_pos().offset(
                    rng.next_u32_bounded(13) as i32 - 6,
                    rng.next_u32_bounded(5) as i32 - 1,
                    rng.next_u32_bounded(13) as i32 - 6,
                );
                b.wander = (self.get_world_block_sync(i.dim, p) == 0).then_some(p);
                b.wander.is_some()
            }
            _ => false,
        }
    }
    pub(super) fn bee_sting(&mut self, id: EntityId, target: EntityId) {
        if let Some(mut b) = self.entities.get_comp_mut::<BeeState>(id) {
            b.stung = true;
            b.rolling = false;
        }
        if let Some(mut c) = self.entities.get_comp_mut::<MobCombatTarget>(id) {
            *c = MobCombatTarget::default();
        }
        let duration = match self.level_data.difficulty {
            2 => 200,
            3 => 360,
            _ => 0,
        };
        if duration > 0 {
            self.apply_effect(target, "minecraft:poison", duration, 0);
        }
    }
    pub(super) async fn bee_step(
        &mut self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        water: bool,
        target: Option<(EntityId, Vec3)>,
        rng: &mut LegacyRandomSource,
    ) -> Option<(BlockPos, f64)> {
        let mut b = *self.entities.get_comp::<BeeState>(id)?;
        b.stay_out = b.stay_out.saturating_sub(1).max(0);
        b.locate_delay = b.locate_delay.saturating_sub(1);
        b.flower_delay = b.flower_delay.saturating_sub(1);
        b.submerged = if water {
            b.submerged.saturating_add(1)
        } else {
            0
        };
        if b.submerged > 20 {
            self.hurt(id, None, DamageKind::Drown, 1.);
        }
        b.rolling = !b.stung && target.is_some_and(|(_, p)| pos.distance_squared(p) < 4.);
        if b.stung {
            b.sting_time += 1;
            if b.sting_time.is_multiple_of(5)
                && rng.next_u32_bounded(1200u32.saturating_sub(b.sting_time).max(1)) == 0
            {
                self.hurt(
                    id,
                    None,
                    DamageKind::Generic,
                    self.entity_health(id).unwrap_or(1.),
                );
                return None;
            }
        }
        if !b.nectar {
            b.ticks = b.ticks.saturating_add(1);
        }
        if self.mob_is_goal_running(id, MobGoal::ValidateFlower) {
            b.flower = None;
        }
        if self.mob_is_goal_running(id, MobGoal::ValidateHive) {
            b.hive = None;
        }
        if self.mob_is_goal_running(id, MobGoal::LocateHive) && b.locate_delay == 0 {
            b.locate_delay = 200;
            let mut cache = OwnedChunkReadCache::new(self.chunks_for_dimension(dim));
            b.hive = super::super::zombie_ai::move_to_block_find_nearest(
                pos.block_pos(),
                20,
                20,
                0,
                |p| {
                    hive(cache.get_block(p))
                        && pos.distance_squared(center(p)) <= 400.
                        && self.hive_available(dim, p)
                },
            );
        }
        if self.mob_is_goal_running(id, MobGoal::EnterHive)
            && let Some(p) = b.hive
            && center(p).distance_squared(pos) < 4.
            && hive(self.get_world_block_sync(dim, p))
        {
            let mut bees = match self.read_block_entity(dim, p).await {
                Some(BlockEntity::Beehive { bees }) => bees,
                _ => Vec::new(),
            };
            if bees.len() < 3 {
                self.dismount_entity(id);
                if let Some(rider) = self
                    .entities
                    .get_comp::<MobMount>(id)
                    .and_then(|m| m.passenger_id)
                {
                    self.dismount_entity(rider);
                }
                if let Some(mut leash) = self.entities.get_comp_mut::<Leashable>(id) {
                    *leash = Leashable::default();
                }
                let mut occupant = NbtCompound::new();
                occupant.insert("entity_data", NbtTag::Compound(self.entity_to_nbt(id)?));
                occupant.insert("ticks_in_hive", NbtTag::Int(0));
                occupant.insert(
                    "min_ticks_in_hive",
                    NbtTag::Int(if b.nectar { 2400 } else { 600 }),
                );
                bees.push(occupant);
                self.write_block_entity(dim, p, BlockEntity::Beehive { bees })
                    .await;
                self.remove_entity(id);
                return None;
            } else {
                b.hive = None;
                b.locate_delay = 200;
            }
        }
        let mut path = None;
        if self.mob_is_goal_running(id, MobGoal::Pollinate)
            && let Some(p) = b.flower
        {
            let mut aim = center(p);
            aim.y += 0.1;
            if pos.distance_squared(aim) < 1.0 {
                b.pollination += 1;
                if b.pollination > 400 {
                    b.nectar = true;
                    b.ticks = 0;
                    b.pollination = 0;
                    b.flower_delay = 200;
                }
                if let Some(mut nav) = self.entities.get_comp_mut::<MobNavigation>(id) {
                    nav.stop();
                    nav.direct_move = Some((aim, 0.35));
                }
            } else {
                path = Some((p.offset(0, 1, 0), 1.2));
            }
        } else {
            b.pollination = 0;
        }
        if self.mob_is_goal_running(id, MobGoal::GoToHive) {
            path = b.hive.map(|p| (p, 1.));
        } else if self.mob_is_goal_running(id, MobGoal::GoToFlower) {
            path = b.flower.map(|p| (p.offset(0, 1, 0), 1.));
        } else if self.mob_is_goal_running(id, MobGoal::BeeWander) {
            path = b.wander.map(|p| (p, 1.));
        }
        if self.mob_is_goal_running(id, MobGoal::GoToHive)
            || self.mob_is_goal_running(id, MobGoal::GoToFlower)
        {
            b.travel += 1;
            if b.travel > 600 {
                if self.mob_is_goal_running(id, MobGoal::GoToHive) {
                    b.hive = None;
                    b.locate_delay = 200;
                } else {
                    b.flower = None;
                }
                b.travel = 0;
                path = None;
            }
        } else {
            b.travel = 0;
        }
        if self.mob_is_goal_running(id, MobGoal::GrowCrop)
            && self.level_data.mob_griefing
            && b.crops < 10
            && rng.next_u32_bounded(30) == 0
        {
            for y in [1, 2] {
                let p = pos.block_pos().offset(0, -y, 0);
                let s = self.get_world_block_sync(dim, p);
                let Some(name) = GameRegistries::global().block_name_static_from_state(s) else {
                    continue;
                };
                if !crate::core::TagRegistry::global()
                    .has_block_tag("minecraft:bee_growables", name)
                {
                    continue;
                }
                let table = BlockStateTable::global();
                if let Some(age) = table
                    .get_property(s, "age")
                    .and_then(|v| v.parse::<u8>().ok())
                {
                    let next = table.with_property(s, "age", &(age + 1).to_string());
                    if next != s {
                        self.set_world_block_in(dim, p, next).await;
                        b.crops += 1;
                        break;
                    }
                }
            }
        }
        *self.entities.get_comp_mut::<BeeState>(id)? = b;
        path
    }

    pub(in crate::server::level) fn release_hive(
        &mut self,
        dim: &str,
        p: BlockPos,
        occupants: Vec<NbtCompound>,
    ) {
        for occupant in occupants {
            let Some(mut tag) = occupant.get_compound("entity_data").cloned() else {
                continue;
            };
            if tag.get_string("id") != Some("minecraft:bee") {
                continue;
            }
            tag.remove("hive_pos");
            tag.insert("CannotEnterHiveTicks", NbtTag::Int(400));
            self.spawn_hive_bee(dim, p, tag);
        }
    }

    fn spawn_hive_bee(&mut self, dim: &str, p: BlockPos, mut tag: NbtCompound) -> bool {
        let pos = center(p);
        tag.insert(
            "Pos",
            NbtTag::List(vec![
                NbtTag::Double(pos.x),
                NbtTag::Double(pos.y),
                NbtTag::Double(pos.z),
            ]),
        );
        let id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
        if !self.spawn_entity_from_nbt(id, &tag) {
            return false;
        }
        self.set_entity_dimension(id, dim);
        true
    }

    // Called from the loaded block-entity pass, which runs every eight ticks.
    pub(in crate::server::level) async fn tick_hive(&mut self, dim: &str, p: BlockPos) {
        let Some(BlockEntity::Beehive { mut bees }) = self.read_block_entity(dim, p).await else {
            return;
        };
        let table = BlockStateTable::global();
        let state = self.get_world_block_sync(dim, p);
        if !hive(state) {
            return;
        }
        let exit = match table.get_property(state, "facing") {
            Some("east") => p.offset(1, 0, 0),
            Some("west") => p.offset(-1, 0, 0),
            Some("south") => p.offset(0, 0, 1),
            _ => p.offset(0, 0, -1),
        };
        let clear = self.is_bright_outside(dim)
            && !self.level_data.raining
            && BlockCollisionTable::global()
                .boxes(self.get_world_block_sync(dim, exit))
                .is_empty();
        let mut honey = table
            .get_property(state, "honey_level")
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or_default();
        let mut remaining = Vec::new();
        for mut o in bees.drain(..) {
            let elapsed = o.get_int("ticks_in_hive").unwrap_or(0);
            let ticks = elapsed.saturating_add(1);
            // Paper ages occupants independently of the post-increment exit timer.
            let minimum = o.get_int("min_ticks_in_hive").unwrap_or(600);
            let counter = o.get_int("zcraft:exit_counter").unwrap_or(elapsed);
            let due = counter > minimum;
            if due || counter != elapsed {
                o.insert(
                    "zcraft:exit_counter",
                    NbtTag::Int(if due {
                        minimum / 2
                    } else {
                        counter.saturating_add(1)
                    }),
                );
            }
            o.insert("ticks_in_hive", NbtTag::Int(ticks));
            if clear
                && due
                && let Some(mut tag) = o.get_compound("entity_data").cloned()
                && tag.get_string("id") == Some("minecraft:bee")
            {
                let nectar = tag.get_byte("HasNectar") == Some(1);
                tag.insert("HasNectar", NbtTag::Byte(0));
                tag.insert("CropsGrownSincePollination", NbtTag::Int(0));
                tag.insert("TicksSincePollination", NbtTag::Int(0));
                let love = tag.get_int("InLove").unwrap_or(0);
                tag.insert("InLove", NbtTag::Int(love.saturating_sub(ticks).max(0)));
                let age = tag.get_int("Age").unwrap_or(0);
                tag.insert(
                    "Age",
                    NbtTag::Int(if age < 0 {
                        age.saturating_add(ticks).min(0)
                    } else {
                        age.saturating_sub(ticks).max(0)
                    }),
                );
                if self.spawn_hive_bee(dim, exit, tag) {
                    if nectar {
                        honey = (honey + 1).min(5);
                    }
                    continue;
                }
            }
            remaining.push(o);
        }
        let new_state = table.with_property(state, "honey_level", &honey.to_string());
        if state != new_state {
            self.set_world_block_in(dim, p, new_state).await;
        }
        self.write_block_entity(dim, p, BlockEntity::Beehive { bees: remaining })
            .await;
    }
}
