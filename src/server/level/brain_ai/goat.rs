//! GoatAi prioritizes ramming over long jumps. Preparation tracks a living
//! target, but the charge commits to the far edge of its last occupied block.
use super::*;
use crate::entity::ai::GOAT;
use crate::entity::components::{GoatState, RamCandidate};
use MemoryModuleType as Mem;

impl BrainTickContext<'_> {
    fn ram_lane(&mut self, target: EntityId) -> Option<RamCandidate> {
        let end = self.level.entity_position(target)?.block_pos();
        let here = self.mob_pos();
        let shapes = BlockCollisionTable::global();
        let mut lanes = Vec::new();
        for (dx, dz) in [(0, 1), (0, -1), (1, 0), (-1, 0)] {
            let mut start = end;
            for n in 0..=7 {
                let p = end.offset(dx * n, 0, dz * n);
                if !self.cache.is_loaded(p.chunk_pos())
                    || shapes
                        .boxes(self.cache.get_block(p.offset(0, -1, 0)))
                        .is_empty()
                    || !shapes.boxes(self.cache.get_block(p)).is_empty()
                    || BlockPathTypeTable::global().type_id(self.cache.get_block(p)) != pt::OPEN
                    || !shapes
                        .boxes(self.cache.get_block(p.offset(0, 1, 0)))
                        .is_empty()
                {
                    break;
                }
                start = p;
            }
            if (start.x - end.x).abs() + (start.z - end.z).abs() >= 4 {
                lanes.push(start);
            }
        }
        let distance = |p: &BlockPos| {
            here.distance_squared(Vec3::new(p.x as f64 + 0.5, p.y as f64, p.z as f64 + 0.5))
        };
        let start = lanes
            .into_iter()
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))?;
        Some(RamCandidate {
            target,
            start,
            end,
            ready: 0,
            elapsed: 0,
        })
    }

    fn ram_victim(&self, id: EntityId) -> bool {
        self.level.mob_kind(id) != Some(GOAT) && self.level.valid_mob_attack(self.mob_id, id)
    }

    fn end_ram(&mut self, brain: &mut MobBrain, cooldown: i32) {
        self.stop_navigation();
        for m in [Mem::RamTarget, Mem::WalkTarget, Mem::LookTarget] {
            brain.erase_memory(m);
        }
        brain.set_memory(Mem::RamCooldownTicks, MemoryValue::Int(cooldown));
        self.level.marine_event(self.mob_id, 59);
        brain.set_active_activity_to_first_valid(&[Activity::LongJump, Activity::Idle]);
    }

    pub(super) fn update_goat(&mut self, brain: &mut MobBrain, rng: &mut LegacyRandomSource) {
        let id = self.mob_id;
        let Some(mut goat) = self.level.entities.get_comp::<GoatState>(id).map(|g| *g) else {
            return;
        };
        let previous = goat.ram.take();
        let fail = if goat.screaming { 100 } else { 600 };
        if brain.has_memory_value(Mem::LongJumpMidJump) {
            return;
        }
        brain.set_active_activity_to_first_valid(&[
            Activity::Ram,
            Activity::LongJump,
            Activity::Idle,
        ]);
        if !brain.is_active(Activity::Ram) || brain.has_memory_value(Mem::IsPanicking) {
            if previous.is_none() {
                return;
            }
            self.end_ram(brain, fail);
        } else if let Some(MemoryValue::Vec3(to)) = brain.get_memory(Mem::RamTarget).cloned() {
            if let Some(mut run) = previous {
                run.elapsed += 1;
                if self.charge_goat(&mut goat, run, to, rng)
                    // Navigation may finish before the next physics step carries the
                    // goat into contact. Only abort a lost path once it stops moving.
                    || (!brain.has_memory_value(Mem::WalkTarget) && self.level.entity_velocity(id).is_none_or(|v|v.x.hypot(v.z)<0.01))
                {
                    let cooldown =
                        fail + rng.next_u32_bounded(if goat.screaming { 201 } else { 5401 }) as i32;
                    self.end_ram(brain, cooldown);
                } else {
                    goat.ram = Some(run);
                }
            } else {
                self.end_ram(brain, fail);
            }
        } else {
            let target = if let Some(run) = previous {
                Some(run.target)
            } else {
                let Some(MemoryValue::EntityList(ids)) =
                    brain.get_memory(Mem::NearestVisibleLivingEntities)
                else {
                    return;
                };
                ids.iter().copied().find(|&t| self.ram_victim(t))
            };
            let candidate = target.filter(|&t| self.ram_victim(t)).and_then(|t| {
                if let Some(run) = previous {
                    if run.elapsed >= 160 {
                        return None;
                    }
                    if self.level.entity_position(t)?.block_pos() == run.end {
                        return Some(run);
                    }
                    self.level.marine_event(id, 59);
                    self.stop_navigation();
                }
                self.ram_lane(t).map(|mut r| {
                    r.elapsed = previous.map_or(0, |p| p.elapsed);
                    r
                })
            });
            if let Some(mut run) = candidate {
                run.elapsed += 1;
                brain.set_memory(
                    Mem::LookTarget,
                    MemoryValue::LookTarget(BrainPositionTarget::Entity {
                        id: run.target,
                        track_eye: true,
                    }),
                );
                if self.mob_pos().block_pos() == run.start {
                    if run.ready == 0 {
                        self.stop_navigation();
                        brain.erase_memory(Mem::WalkTarget);
                        self.level.marine_event(id, 58);
                    }
                    run.ready += 1;
                    if run.ready > 20 {
                        let x = (run.end.x - run.start.x).signum() as f64;
                        let z = (run.end.z - run.start.z).signum() as f64;
                        let to = Vec3::new(
                            run.end.x as f64 + 0.5 + 0.5 * x,
                            run.end.y as f64,
                            run.end.z as f64 + 0.5 + 0.5 * z,
                        );
                        brain.set_memory(Mem::RamTarget, MemoryValue::Vec3(to));
                        brain.set_memory(
                            Mem::WalkTarget,
                            MemoryValue::WalkTarget(BrainWalkTarget {
                                target: BrainPositionTarget::Pos(to),
                                speed_modifier: 3.,
                                close_enough_dist: 0,
                            }),
                        );
                        run.elapsed = 0;
                        self.side_effects.sounds.push((
                            self.dim_id.clone(),
                            self.mob_pos(),
                            if goat.screaming {
                                "minecraft:entity.goat.screaming.prepare_ram"
                            } else {
                                "minecraft:entity.goat.prepare_ram"
                            },
                            1.,
                        ));
                    }
                } else {
                    run.ready = 0;
                    brain.set_memory(
                        Mem::WalkTarget,
                        MemoryValue::WalkTarget(BrainWalkTarget {
                            target: BrainPositionTarget::Block(run.start),
                            speed_modifier: 1.25,
                            close_enough_dist: 0,
                        }),
                    );
                }
                goat.ram = Some(run);
            } else {
                self.end_ram(brain, fail);
            }
        }
        if let Some(mut slot) = self.level.entities.get_comp_mut::<GoatState>(id) {
            *slot = goat;
        }
    }

    fn charge_goat(
        &mut self,
        goat: &mut GoatState,
        run: RamCandidate,
        to: Vec3,
        rng: &mut LegacyRandomSource,
    ) -> bool {
        let id = self.mob_id;
        let pos = self.mob_pos();
        let bb = self.collider.bounding_box(pos);
        let dir = Vec3::new(
            (run.end.x - run.start.x).signum() as f64,
            0.,
            (run.end.z - run.start.z).signum() as f64,
        );
        let baby = self.level.mob_is_baby(id) == Some(true);
        let victim = self
            .level
            .entities
            .query::<(&EntityIdentity, &Transform, &Collider, &LivingStats)>()
            .iter()
            .find(|(e, t, c, _)| {
                bb.intersects(&c.bounding_box(t.position)) && self.ram_victim(e.id)
            })
            .map(|(e, _, _, _)| e.id);
        if let Some(other) = victim {
            self.melee_attacks
                .push((id, other, if baby { 1. } else { 2. }));
            let force = (GOAT.move_speed() * 3.0 * 1.65).clamp(0.2, 3.0);
            self.level
                .apply_knockback_to(other, dir, force * if baby { 1. } else { 2.5 });
        } else {
            let front = Vec3::new(pos.x + dir.x, pos.y, pos.z + dir.z).block_pos();
            let breaks = [front, front.offset(0, 1, 0)].into_iter().any(|p| {
                GameRegistries::global()
                    .block_name_static_from_state(self.cache.get_block(p))
                    .is_some_and(|name| {
                        TagRegistry::global().has_block_tag("minecraft:snaps_goat_horn", name)
                    })
            });
            if !breaks {
                return run.elapsed >= 200
                    || (to.x - pos.x) * dir.x + (to.z - pos.z) * dir.z <= 0.25;
            }
            if !baby && goat.horns.contains(&true) {
                let side = if goat.horns[0] && goat.horns[1] {
                    rng.next_u32_bounded(2) as usize
                } else {
                    usize::from(goat.horns[1])
                };
                goat.horns[side] = false;
                self.level
                    .marine_sync(id, (18 + side as u8, EntityDataValue::Boolean(false)));
                if let Some(stack) = crate::entity::ItemStack::from_name("minecraft:goat_horn", 1) {
                    self.level
                        .spawn_item_entity_in(&self.dim_id, stack, pos, 10);
                }
                self.side_effects.sounds.push((
                    self.dim_id.clone(),
                    pos,
                    "minecraft:entity.goat.horn_break",
                    1.,
                ));
            }
        }
        self.side_effects.sounds.push((
            self.dim_id.clone(),
            pos,
            if goat.screaming {
                "minecraft:entity.goat.screaming.ram_impact"
            } else {
                "minecraft:entity.goat.ram_impact"
            },
            1.,
        ));
        true
    }
}
