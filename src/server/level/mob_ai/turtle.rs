use super::*;
use crate::entity::aquatic::TurtleState;
use crate::entity::physics::is_water;

fn center(b: BlockPos) -> Vec3 {
    Vec3::new(b.x as f64 + 0.5, b.y as f64 + 0.5, b.z as f64 + 0.5)
}

impl ServerLevel {
    fn nest_site(&self, dim: &str, p: BlockPos) -> bool {
        self.get_world_block_sync(dim, p.offset(0, 1, 0)) == 0
            && GameRegistries::global()
                .block_name_static_from_state(self.get_world_block_sync(dim, p))
                .is_some_and(|name| {
                    crate::core::TagRegistry::global().has_block_tag("minecraft:sand", name)
                })
    }
    pub(super) fn turtle_goal(
        &self,
        i: &ActionGoalInputs<'_>,
        goal: MobGoal,
        running: bool,
        baby: bool,
        love: bool,
        rng: &mut LegacyRandomSource,
    ) -> bool {
        let Some(mut t) = self.entities.get_comp_mut::<TurtleState>(i.mob_id) else {
            return false;
        };
        let distance = i.pos.distance_squared(center(t.home));
        match goal {
            MobGoal::TurtleHome => {
                if running {
                    return distance >= 49. && t.home_ticks <= 600;
                }
                if baby || !(t.egg || rng.next_u32_bounded(350) == 0 && distance >= 4096.) {
                    return false;
                }
                t.home_ticks = 0;
                true
            }
            MobGoal::TurtleTravel => {
                if t.egg || love || !i.in_water {
                    return false;
                }
                if running {
                    return self.active_block_goal(i.mob_id).is_some();
                }
                let x = rng.next_u32_bounded(1025) as i32 - 512;
                let y = rng.next_u32_bounded(9) as i32 - 4;
                let z = rng.next_u32_bounded(1025) as i32 - 512;
                t.travel = Some(i.pos.block_pos().offset(
                    x,
                    if i.pos.y + y as f64 > f64::from(i.sea_level - 1) {
                        0
                    } else {
                        y
                    },
                    z,
                ));
                true
            }
            MobGoal::TurtleWater | MobGoal::TurtleLayEgg => {
                let nest = goal == MobGoal::TurtleLayEgg;
                if nest && (!t.egg || distance >= 81.) || !nest && (i.in_water || t.egg && !baby) {
                    return false;
                }
                let slot = usize::from(nest);
                let valid = |p| {
                    if nest {
                        self.nest_site(i.dim, p)
                    } else {
                        is_water(self.get_world_block_sync(i.dim, p))
                    }
                };
                if running {
                    return t.tries[slot] <= 1200
                        && (if nest { t.nest } else { t.water }).is_some_and(valid);
                }
                if t.search[slot] > 0 {
                    t.search[slot] -= 1;
                    return false;
                }
                t.search[slot] = reduced_tick_delay(200 + rng.next_u32_bounded(200)) as u16;
                let dest = super::super::zombie_ai::move_to_block_find_nearest(
                    i.pos.block_pos(),
                    if nest { 16 } else { 24 },
                    1,
                    if nest { 0 } else { -1 },
                    valid,
                );
                if nest {
                    t.nest = dest;
                } else {
                    t.water = dest;
                }
                t.tries[slot] = 0;
                dest.is_some()
            }
            _ => false,
        }
    }
    pub(super) async fn turtle_step(
        &mut self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        wet: bool,
        rng: &mut LegacyRandomSource,
    ) -> Option<(BlockPos, f64)> {
        let mut t = self.entities.get_comp::<TurtleState>(id).map(|s| *s)?;
        let running = |goal| self.mob_is_goal_running(id, goal);
        let digging = t.digging != 0;
        let mut path = None;
        if !running(MobGoal::TurtleHome) {
            t.home_ticks = 0;
        }
        if running(MobGoal::TurtleLayEgg)
            && let Some(sand) = t.nest
        {
            let p = sand.offset(0, 1, 0);
            if !wet && pos.distance_squared(center(p)) < 1. && self.nest_site(dim, sand) {
                if t.digging > 200 {
                    let eggs = 1 + rng.next_u32_bounded(4);
                    let state = BlockStateTable::global().state_id_from_str_pairs(
                        "minecraft:turtle_egg",
                        &[("eggs", &eggs.to_string()), ("hatch", "0")],
                    )?;
                    self.set_world_block_in(dim, p, state).await;
                    self.marine_sound(id, "minecraft:entity.turtle.lay_egg");
                    t.egg = false;
                    t.digging = 0;
                    self.marine_sync(id, (17, EntityDataValue::Boolean(false)));
                    if let Some(mut a) = self.entities.get_comp_mut::<Ageable>(id) {
                        a.love_ticks = 600;
                    }
                } else {
                    t.digging = t.digging.max(1) + 1;
                }
            } else {
                t.tries[1] += 1;
                path = Some((p, 1.));
            }
        } else {
            t.digging = 0;
            if running(MobGoal::TurtleWater) {
                t.tries[0] += 1;
                path = t.water.map(|p| {
                    (
                        p.offset(0, 1, 0),
                        if self.mob_is_baby(id) == Some(true) {
                            2.
                        } else {
                            1.
                        },
                    )
                });
            } else if !running(MobGoal::Panic)
                && !running(MobGoal::TemptFood)
                && !running(MobGoal::Breed)
            {
                let home = running(MobGoal::TurtleHome);
                if home && pos.distance_squared(center(t.home)) < 256. {
                    t.home_ticks = t.home_ticks.saturating_add(1);
                }
                let target = if home {
                    Some(t.home)
                } else if running(MobGoal::TurtleTravel) {
                    t.travel
                } else {
                    None
                };
                if let Some(p) = target
                    && pos.distance_squared(center(p)) >= 49.
                {
                    let d = center(p);
                    let len = pos.distance_squared(d).sqrt();
                    let scale = (16. / len).min(1.);
                    let dest = Vec3::new(
                        pos.x + (d.x - pos.x) * scale,
                        pos.y + (d.y - pos.y) * scale,
                        pos.z + (d.z - pos.z) * scale,
                    )
                    .block_pos();
                    if home || is_water(self.get_world_block_sync(dim, dest)) {
                        path = Some((dest, 1.));
                    } else {
                        let mut cache = OwnedChunkReadCache::new(self.chunks_for_dimension(dim));
                        path = swim_destination(&mut cache, pos, rng, 10, 4, None).map(|p| (p, 1.));
                    }
                }
            }
        }
        if digging != (t.digging != 0) {
            self.marine_sync(id, (18, EntityDataValue::Boolean(t.digging != 0)));
        }
        *self.entities.get_comp_mut::<TurtleState>(id)? = t;
        path
    }
}
