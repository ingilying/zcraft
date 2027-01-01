use super::*;

impl ServerLevel {
    // Preserve slot identity when the snow variant favors fish over land prey.
    pub(super) fn fox_targets(&self, id: EntityId) -> [GoalDefinition<TargetGoal>; 4] {
        let mut defs: [_; 4] = TargetGoal::registrations(FOX).try_into().unwrap();
        if self
            .entities
            .get_comp::<FoxState>(id)
            .is_some_and(|f| f.snow)
        {
            defs[1].priority = 6;
            defs[2].priority = 6;
            defs[1..].rotate_right(1);
        } else {
            defs[3].priority = 6;
        }
        defs
    }

    fn fox_berries(&self, dim: &str, p: BlockPos) -> Option<(u32, bool)> {
        let state = self.get_world_block_sync(dim, p);
        let table = BlockStateTable::global();
        match GameRegistries::global()
            .block_name_from_state(state)
            .as_deref()?
        {
            "minecraft:sweet_berry_bush"
                if matches!(table.get_property(state, "age"), Some("2" | "3")) =>
            {
                Some((state, false))
            }
            "minecraft:cave_vines" | "minecraft:cave_vines_plant"
                if table.get_property(state, "berries") == Some("true") =>
            {
                Some((state, true))
            }
            _ => None,
        }
    }

    pub(super) fn fox_can_use(
        &self,
        i: &ActionGoalInputs<'_>,
        goal: MobGoal,
        running: bool,
        rng: &mut LegacyRandomSource,
    ) -> bool {
        let id = i.mob_id;
        let Some(f) = self.entities.get_comp::<FoxState>(id).map(|f| *f) else {
            return false;
        };
        match goal {
            MobGoal::Faceplant => f.faceplant > 0,
            MobGoal::StalkPrey => {
                let Some(target) = self.mob_target(id).flatten() else {
                    return false;
                };
                i.has_target
                    && f.flags & (16 | 32 | 64) == 0
                    && f.crouch < 15
                    && matches!(
                        self.mob_kind(target),
                        Some(MobKind::Chicken | crate::entity::ai::RABBIT)
                    )
                    && (running
                        || self
                            .entities
                            .position(target)
                            .is_some_and(|p| p.distance_squared(i.pos) > 36.))
            }
            MobGoal::FoxPounce => {
                i.has_target
                    && if running {
                        !i.on_ground
                    } else {
                        f.crouch >= 15 && i.on_ground
                    }
            }
            _ if i.has_target || f.flags & (16 | 32 | 64) != 0 => false,
            MobGoal::Perch => {
                if running {
                    return f.perch > 0;
                }
                if !i.on_ground
                    || rng.next_f32() >= 0.02
                    || self.fox_alerted(i.dim, i.pos, &f.trusted)
                {
                    return false;
                }
                self.entities.get_comp_mut::<FoxState>(id).unwrap().perch =
                    (2 + rng.next_u32_bounded(3) as u16) * (80 + rng.next_u32_bounded(20) as u16);
                true
            }
            MobGoal::FoxBerries => {
                if running {
                    return f
                        .berries
                        .is_some_and(|p| self.fox_berries(i.dim, p).is_some());
                }
                if f.search_delay > 0 {
                    return false;
                }
                let found = super::super::zombie_ai::move_to_block_find_nearest(
                    i.pos.block_pos(),
                    12,
                    2,
                    0,
                    |p| self.fox_berries(i.dim, p).is_some(),
                );
                let mut fox = self.entities.get_comp_mut::<FoxState>(id).unwrap();
                fox.search_delay = 200 + rng.next_u32_bounded(200) as u16;
                fox.wait = 0;
                fox.berries = found;
                found.is_some()
            }
            MobGoal::FoxItems => {
                if self
                    .entities
                    .get_comp::<HandEquipment>(id)
                    .is_none_or(|h| !h.main_hand.is_empty())
                {
                    return false;
                }
                if running {
                    return f
                        .item
                        .is_some_and(|item| self.entities.position(item).is_some());
                }
                if rng.next_u32_bounded(reduced_tick_delay(10)) != 0 {
                    return false;
                }
                let found = self
                    .entities
                    .query::<(&EntityIdentity, &Transform, &crate::entity::ItemEntityData)>()
                    .iter()
                    .filter(|(ident, tf, item)| {
                        ident.dimension == i.dim
                            && item.pickup_delay_ticks == 0
                            && !item.stack.is_empty()
                            && tf.position.distance_squared(i.pos) <= 64.
                    })
                    .min_by(|a, b| {
                        a.1.position
                            .distance_squared(i.pos)
                            .total_cmp(&b.1.position.distance_squared(i.pos))
                    })
                    .map(|(ident, _, _)| ident.id);
                self.entities.get_comp_mut::<FoxState>(id).unwrap().item = found;
                found.is_some()
            }
            MobGoal::FoxVillage => {
                if running {
                    return self.active_block_goal(id).is_some();
                }
                if i.bright || rng.next_u32_bounded(reduced_tick_delay(200)) != 0 {
                    return false;
                }
                let poi = self.occupied_village_pois(i.dim).into_iter().find(|p| {
                    let d = center(*p).distance_squared(i.pos);
                    (4.0..=1024.).contains(&d)
                });
                self.entities.get_comp_mut::<FoxState>(id).unwrap().village = poi;
                poi.is_some()
            }
            _ => false,
        }
    }

    pub(super) async fn fox_step(
        &mut self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        target: Option<(EntityId, Vec3)>,
        rng: &mut LegacyRandomSource,
        hits: &mut Vec<(EntityId, EntityId, f32)>,
    ) -> Option<(BlockPos, f64)> {
        let mut f = *self.entities.get_comp::<FoxState>(id)?;
        let active = |g| self.mob_is_goal_running(id, g);
        let mut path = None;
        f.search_delay = f.search_delay.saturating_sub(1);
        f.faceplant = f.faceplant.saturating_sub(1);
        // Landing can occur on either half of the selector cadence. Check the
        // previous pose even if this pass has just stopped the pounce goal.
        if f.flags & 16 != 0
            && self.entity_transform(id).is_some_and(|tf| tf.on_ground)
            && target.is_none_or(|(_, p)| pos.distance_squared(p) > 4.)
            && GameRegistries::global()
                .block_name_static_from_state(self.get_world_block_sync(dim, pos.block_pos()))
                == Some("minecraft:snow")
        {
            f.faceplant = 40;
            if let Some(mut c) = self.entities.get_comp_mut::<MobCombatTarget>(id) {
                c.target_entity = None;
                c.target_selector = Default::default();
            }
            if let Some(mut tf) = self.entities.get_comp_mut::<Transform>(id) {
                tf.pitch = 60.;
                tf.dirty = true;
            }
        }
        f.flags &= 32 | 128;
        if target.is_none() {
            f.flags &= !128;
        }
        if active(MobGoal::Perch) {
            f.flags |= 1;
            f.perch = f.perch.saturating_sub(1);
            if f.perch % 80 == 0
                && let Some(mut c) = self.entities.get_comp_mut::<MobControls>(id)
            {
                c.look_control.set_look_at_default(turn_target(
                    pos,
                    f64::from(rng.next_f32()) * std::f64::consts::TAU,
                ));
            }
        }
        if active(MobGoal::Faceplant) {
            f.flags |= 64;
        }
        if active(MobGoal::FoxVillage) {
            path = f.village.map(|p| (p, 1.));
        }
        if active(MobGoal::StalkPrey)
            && let Some((_, p)) = target
        {
            if pos.distance_squared(p) > 36. {
                path = Some((p.block_pos(), 1.5));
            } else {
                f.flags |= 12;
                f.crouch = f.crouch.saturating_add(1);
                if let Some(mut nav) = self.entities.get_comp_mut::<MobNavigation>(id) {
                    nav.stop();
                }
            }
        } else if f.faceplant == 0
            && active(MobGoal::FoxPounce)
            && let Some((victim, p)) = target
        {
            let d = pos.distance_squared(p).sqrt();
            if f.crouch >= 15 {
                f.crouch = 0;
                if let Some(mut v) = self.entities.get_comp_mut::<Velocity>(id) {
                    v.0.x += (p.x - pos.x) * 0.8 / d.max(0.001);
                    v.0.z += (p.z - pos.z) * 0.8 / d.max(0.001);
                    v.0.y += 0.9;
                }
            }
            f.flags |= 16;
            if d <= 2.
                && let Some(mut c) = self.entities.get_comp_mut::<MobCore>(id)
                && c.attack_cooldown == 0
            {
                hits.push((id, victim, 2.));
                c.attack_cooldown = 20;
            }
        } else {
            f.crouch = 0;
        }
        let empty = self
            .entities
            .get_comp::<HandEquipment>(id)
            .is_some_and(|h| h.main_hand.is_empty());
        if !empty {
            f.food_ticks = f.food_ticks.saturating_add(1);
            if f.food_ticks > 600
                && target.is_none()
                && f.flags == 0
                && self
                    .entities
                    .get_comp::<HandEquipment>(id)
                    .is_some_and(|h| {
                        GameplayTables::global().item_nutrition(h.main_hand.item_id) > 0
                    })
            {
                self.set_mob_main_hand(id, ItemStack::empty());
                f.food_ticks = 0;
            }
        } else {
            f.food_ticks = 0;
        }
        if self.mob_is_goal_running(id, MobGoal::FoxItems)
            && let Some(item) = f.item
            && let Some(p) = self.entities.position(item)
        {
            if pos.distance_squared(p) > 1.5 {
                path = Some((p.block_pos(), 1.2));
            } else if empty && self.level_data.mob_griefing {
                let taken = self
                    .entities
                    .get_comp_mut::<crate::entity::ItemEntityData>(item)
                    .map(|mut i| i.stack.split(1));
                if let Some(stack) = taken {
                    self.set_mob_main_hand(id, stack);
                }
                if self
                    .entities
                    .get_comp::<crate::entity::ItemEntityData>(item)
                    .is_some_and(|i| i.stack.is_empty())
                {
                    self.remove_entity(item);
                }
            }
        }
        if self.mob_is_goal_running(id, MobGoal::FoxBerries)
            && let Some(p) = f.berries
        {
            if pos.distance_squared(center(p)) >= 4. {
                path = Some((p, 1.2));
            } else {
                f.wait = f.wait.saturating_add(1);
                if f.wait >= 40
                    && let Some((state, vines)) = self.fox_berries(dim, p)
                {
                    f.berries = None;
                    if self.level_data.mob_griefing {
                        let table = BlockStateTable::global();
                        let next = if vines {
                            table.with_property(state, "berries", "false")
                        } else {
                            table.with_property(state, "age", "1")
                        };
                        self.set_world_block_in(dim, p, next).await;
                        let name = if vines {
                            "minecraft:glow_berries"
                        } else {
                            "minecraft:sweet_berries"
                        };
                        let mut count = if vines {
                            1
                        } else {
                            1 + rng.next_u32_bounded(2) as i32
                                + i32::from(table.get_property(state, "age") == Some("3"))
                        };
                        if empty && !vines {
                            self.set_mob_main_hand(id, ItemStack::from_name(name, 1)?);
                            count -= 1;
                        }
                        if count > 0 {
                            self.spawn_item_entity_in(
                                dim,
                                ItemStack::from_name(name, count as _)?,
                                center(p),
                                10,
                            );
                        }
                    }
                }
            }
        }
        *self.entities.get_comp_mut::<FoxState>(id)? = f;
        path
    }
}
fn center(p: BlockPos) -> Vec3 {
    Vec3::new(p.x as f64 + 0.5, p.y as f64, p.z as f64 + 0.5)
}
