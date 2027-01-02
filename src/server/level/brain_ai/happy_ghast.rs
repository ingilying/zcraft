//! Paper `HappyGhast` and `HappyGhastAi`: baby Brain <-> adult goals switch, harness riding,
//! up to 4 passengers, still timeout, home restriction, and continuous healing.
use super::*;
use crate::entity::{
    ItemStack, MoveIntent,
    ai::MobGoal,
    components::{HappyGhastState, Leashable, MobMount},
};
use crate::protocol::entity_data::{EntityDataValue, encode_set_equipment};
use crate::protocol::packets::ids;
use crate::server::level::{OutboundPacket, Velocity};
use MemoryModuleType as Mem;

fn wrap_degrees_90(angle: f32) -> f32 {
    let mut a = angle % 90.0;
    if a >= 45.0 {
        a -= 90.0;
    }
    if a < -45.0 {
        a += 90.0;
    }
    a
}

fn wrap_degrees(angle: f32) -> f32 {
    let mut a = angle % 360.0;
    if a >= 180.0 {
        a -= 360.0;
    }
    if a < -180.0 {
        a += 360.0;
    }
    a
}

impl ServerLevel {
    pub(in crate::server::level) fn happy_ghast_stays_still(&self, id: EntityId) -> bool {
        self.entities
            .get_comp::<HappyGhastState>(id)
            .is_some_and(|g| g.is_on_still_timeout())
    }

    pub(in crate::server::level) fn happy_ghast_has_harness(&self, id: EntityId) -> bool {
        self.entities
            .get_comp::<HappyGhastState>(id)
            .is_some_and(|g| g.has_harness())
    }

    pub(in crate::server::level) fn player_holds_happy_ghast_tempt(
        &self,
        player_id: EntityId,
        ghast_id: EntityId,
        is_baby: bool,
    ) -> bool {
        let harnessed = self.happy_ghast_has_harness(ghast_id);
        let tag = if !harnessed && !is_baby {
            "minecraft:happy_ghast_tempt_items"
        } else {
            "minecraft:happy_ghast_food"
        };
        self.with_player(player_id, |player| {
            let regs = GameRegistries::global();
            [
                player.inventory.held_item(),
                player.inventory.get(crate::entity::OFFHAND_SLOT),
            ]
            .into_iter()
            .any(|held| {
                !held.is_empty()
                    && regs.items.get_key_by_id(held.item_id).is_some_and(|name| {
                        TagRegistry::global().has_item_tag(tag, &name.to_string())
                    })
            })
        })
        .unwrap_or(false)
    }

    pub(in crate::server::level) fn happy_ghast_scan_player_above(&self, id: EntityId) -> bool {
        let dim = self.entity_dimension(id);
        let Some(bb) = self
            .entities
            .query_one::<(&Transform, &Collider)>(id)
            .get()
            .ok()
            .map(|(tf, col)| col.bounding_box(tf.position))
        else {
            return false;
        };
        let min_x = bb.min_x - 1.0;
        let max_x = bb.max_x + 1.0;
        let min_y = bb.max_y - 1e-5;
        let max_y = bb.max_y + (bb.max_y - bb.min_y) * 0.5;
        let min_z = bb.min_z - 1.0;
        let max_z = bb.max_z + 1.0;
        for (ident, tf, living, player) in self
            .entities
            .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
            .iter()
        {
            if ident.dimension != dim || living.dead || player.game_mode == GameMode::Spectator {
                continue;
            }
            // Check root vehicle is not a HappyGhast.
            let root = player.riding_vehicle_id.unwrap_or(ident.id);
            if self.mob_kind(root) == Some(crate::entity::ai::HAPPY_GHAST) {
                continue;
            }
            let p = self
                .entities
                .transform(root)
                .map_or(tf.position, |t| t.position);
            if p.x >= min_x
                && p.x <= max_x
                && p.y >= min_y
                && p.y <= max_y
                && p.z >= min_z
                && p.z <= max_z
            {
                return true;
            }
        }
        false
    }

    pub(in crate::server::level) fn happy_ghast_on_add_passenger(
        &mut self,
        ghast_id: EntityId,
        was_empty: bool,
    ) {
        if was_empty {
            self.marine_sound(
                ghast_id,
                "minecraft:entity.happy_ghast.harness_goggles_down",
            );
        }
        let above = self.happy_ghast_scan_player_above(ghast_id);
        let mut sync_still = None;
        if let Some(mut g) = self.entities.get_comp_mut::<HappyGhastState>(ghast_id) {
            if !above {
                g.still_timeout = 0;
            } else if g.still_timeout > 10 {
                g.still_timeout = 10;
            }
            let still = g.still_timeout > 0;
            if still != g.synced_still {
                g.synced_still = still;
                sync_still = Some(still);
            }
        }
        if let Some(still) = sync_still {
            self.marine_sync(ghast_id, (19, EntityDataValue::Boolean(still)));
        }
    }

    pub(in crate::server::level) fn happy_ghast_on_remove_passenger(
        &mut self,
        ghast_id: EntityId,
        passenger_id: EntityId,
        now_empty: bool,
    ) {
        let top = self
            .entities
            .query_one::<(&Transform, &Collider)>(ghast_id)
            .get()
            .ok()
            .map(|(tf, col)| Vec3::new(tf.position.x, tf.position.y + col.height, tf.position.z));
        if let Some(top) = top {
            self.entities
                .set_transform(passenger_id, top, None, None, false);
        }
        let mut sync_still = None;
        if let Some(mut g) = self.entities.get_comp_mut::<HappyGhastState>(ghast_id) {
            g.still_timeout = 10;
            if now_empty {
                g.home = None;
            }
            if !g.synced_still {
                g.synced_still = true;
                sync_still = Some(true);
            }
        }
        if let Some(still) = sync_still {
            self.marine_sync(ghast_id, (19, EntityDataValue::Boolean(still)));
        }
        if now_empty {
            self.marine_sound(ghast_id, "minecraft:entity.happy_ghast.harness_goggles_up");
        }
    }

    pub(in crate::server::level) fn happy_ghast_sync_age_mode(&mut self, id: EntityId) {
        let is_baby = self.mob_is_baby(id).unwrap_or(false);
        let Some(was_baby) = self
            .entities
            .get_comp::<HappyGhastState>(id)
            .map(|g| g.was_baby)
        else {
            return;
        };
        if is_baby == was_baby {
            return;
        }
        if let Some(mut g) = self.entities.get_comp_mut::<HappyGhastState>(id) {
            g.was_baby = is_baby;
            g.destination = None;
            if is_baby {
                g.still_timeout = 0;
                g.synced_still = false;
            }
        }
        if is_baby {
            // Baby uses Brain, not adult goals.
            for goal in [MobGoal::Float, MobGoal::TemptFood, MobGoal::GhastFloat] {
                self.remove_mob_goal(id, goal);
            }
            self.marine_sync(id, (19, EntityDataValue::Boolean(false)));
        } else {
            // Growing into adult restores adult goals and clears Brain state.
            self.restore_mob_goals(id);
            if let Some(mut brain) = self.entities.get_comp_mut::<MobBrain>(id) {
                brain.clear_memories();
            }
        }
        let (hw, h) = if is_baby { (0.475, 0.95) } else { (2.0, 4.0) };
        if let Some(mut col) = self.entities.get_comp_mut::<Collider>(id) {
            *col = Collider::new(hw, h);
        }
    }

    pub(in crate::server::level) fn tick_happy_ghast(
        &mut self,
        id: EntityId,
        dim: &str,
        cache: &mut OwnedChunkReadCache,
        rng: &mut LegacyRandomSource,
    ) {
        self.happy_ghast_sync_age_mode(id);
        let is_baby = self.mob_is_baby(id).unwrap_or(false);
        let pos = match self.entity_position(id) {
            Some(p) => p,
            None => return,
        };
        let height = self
            .entities
            .get_comp::<Collider>(id)
            .map_or(4.0, |c| c.height);
        let is_vehicle = self
            .entities
            .get_comp::<MobMount>(id)
            .is_some_and(|m| m.passenger_id.is_some());
        let leashed = self
            .entities
            .get_comp::<Leashable>(id)
            .is_some_and(|l| l.leashed_to.is_some());
        let player_above = !is_baby && self.happy_ghast_scan_player_above(id);
        let mut sync_still = None;
        let mut sync_leash = None;
        let mut still_now = false;
        let mut has_harness = false;
        let mut tick_count = 0u32;
        if let Some(mut g) = self.entities.get_comp_mut::<HappyGhastState>(id) {
            g.tick_count = g.tick_count.saturating_add(1);
            tick_count = g.tick_count;
            if g.leash_holder_time > 0 {
                g.leash_holder_time -= 1;
            }
            let lh = g.leash_holder_time > 0;
            if lh != g.synced_leash_holder {
                g.synced_leash_holder = lh;
                sync_leash = Some(lh);
            }
            if g.still_timeout > 0 && tick_count > 60 {
                g.still_timeout -= 1;
            }
            if player_above {
                g.still_timeout = 10;
            }
            still_now = g.still_timeout > 0;
            if still_now != g.synced_still {
                g.synced_still = still_now;
                sync_still = Some(still_now);
            }
            has_harness = g.has_harness();
            // checkRestriction
            if !leashed && !is_vehicle {
                let radius = if !is_baby && !has_harness { 64 } else { 32 };
                let bp = pos.block_pos();
                let need_reset = g.home.is_none_or(|(h, r)| {
                    r != radius || {
                        let d2 = ((h.x - bp.x).pow(2) + (h.y - bp.y).pow(2) + (h.z - bp.z).pow(2))
                            as f64;
                        d2 >= f64::from(radius + 16).powi(2)
                    }
                });
                if need_reset {
                    g.home = Some((bp, radius));
                }
            }
        }
        if let Some(lh) = sync_leash {
            self.marine_sync(id, (18, EntityDataValue::Boolean(lh)));
        }
        if let Some(still) = sync_still {
            self.marine_sync(id, (19, EntityDataValue::Boolean(still)));
        }
        // continuousHeal (Paper Entity.isInClouds: overworld cloud band [192..=196])
        if let Some(mut living) = self.entities.get_comp_mut::<LivingStats>(id)
            && !living.dead
            && living.health < living.max_health
        {
            let in_clouds =
                dim == "minecraft:overworld" && pos.y + height >= 192.0 && pos.y <= 196.0;
            let fast = in_clouds || self.level_data.raining;
            let interval = if fast { 20 } else { 600 };
            if tick_count > 0 && tick_count.is_multiple_of(interval) {
                living.health = (living.health + 1.0).min(living.max_health);
            }
        }
        if still_now {
            if let Some((tf, vel, intent)) =
                self.entities
                    .query_one_mut::<(&mut Transform, &mut Velocity, &mut MoveIntent)>(id)
            {
                vel.0 = Vec3::ZERO;
                intent.velocity = Vec3::ZERO;
                intent.jump = false;
                let close = wrap_degrees_90(tf.yaw);
                if close.abs() > 0.01 {
                    tf.yaw -= close;
                    tf.dirty = true;
                }
            }
            if let Some(mut g) = self.entities.get_comp_mut::<HappyGhastState>(id) {
                g.destination = None;
            }
            return;
        }
        if is_baby || (is_vehicle && has_harness) {
            return;
        }
        // Adult goals: Float, TemptFood (ForNonPathfinders), GhastFloat (RandomFloatAroundGoal).
        let bb = self
            .entities
            .get_comp::<Collider>(id)
            .map(|c| c.bounding_box(pos));
        if self.mob_is_goal_running(id, MobGoal::Float)
            && bb.is_some_and(|b| {
                let fl = crate::entity::physics::body_fluid(b, |p| cache.get_block(p));
                fl.water() || !matches!(fl, crate::entity::physics::Fluid::Dry)
            })
            && let Some(mut vel) = self.entities.get_comp_mut::<Velocity>(id)
        {
            vel.0.y += 0.04;
        }
        if self.mob_is_goal_running(id, MobGoal::TemptFood) {
            // Find nearest tempting player within 16 blocks.
            let mut best: Option<(f64, EntityId, Vec3)> = None;
            for (ident, tf, living, player) in self
                .entities
                .query::<(&EntityIdentity, &Transform, &LivingStats, &PlayerState)>()
                .iter()
            {
                if ident.dimension != dim || living.dead || player.game_mode == GameMode::Spectator
                {
                    continue;
                }
                let d2 = pos.distance_squared(tf.position);
                if d2 <= 256.0
                    && self.player_holds_happy_ghast_tempt(ident.id, id, is_baby)
                    && best.is_none_or(|(bd, _, _)| d2 < bd)
                {
                    best = Some((d2, ident.id, tf.position));
                }
            }
            if let Some((d2, _, ppos)) = best {
                let dx = ppos.x - pos.x;
                let dy = (ppos.y + 1.0) - (pos.y + 2.0);
                let dz = ppos.z - pos.z;
                if let Some(mut tf) = self.entities.get_comp_mut::<Transform>(id) {
                    tf.yaw = -(dx.atan2(dz).to_degrees() as f32);
                    tf.dirty = true;
                }
                if d2 > 49.0 {
                    let len = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-6);
                    if let Some(mut intent) = self.entities.get_comp_mut::<MoveIntent>(id) {
                        intent.velocity =
                            Vec3::new(dx / len * 0.08, dy / len * 0.08, dz / len * 0.08);
                    }
                }
            }
            return;
        }
        if self.mob_is_goal_running(id, MobGoal::GhastFloat) {
            let home = self
                .entities
                .get_comp::<HappyGhastState>(id)
                .and_then(|g| g.home);
            let mut dest = self
                .entities
                .get_comp::<HappyGhastState>(id)
                .and_then(|g| g.destination);
            if dest.is_none_or(|d| !(1.0..=3600.0).contains(&pos.distance_squared(d))) {
                let mut offset = || f64::from(rng.next_f32() * 2.0 - 1.0) * 16.0;
                dest = (0..32).find_map(|_| {
                    let p = Vec3::new(pos.x + offset(), pos.y + offset(), pos.z + offset());
                    let bp = p.block_pos();
                    let in_home = home.is_none_or(|(h, r)| {
                        p.distance_squared(Vec3::new(
                            h.x as f64 + 0.5,
                            h.y as f64 + 0.5,
                            h.z as f64 + 0.5,
                        )) < f64::from(r).powi(2)
                    });
                    (in_home && cache.is_loaded(bp.chunk_pos()) && cache.get_block(bp) == 0)
                        .then_some(p)
                });
                if let Some(mut g) = self.entities.get_comp_mut::<HappyGhastState>(id) {
                    g.destination = dest;
                }
            }
            if let Some(target) = dest {
                let dx = target.x - pos.x;
                let dy = target.y - pos.y;
                let dz = target.z - pos.z;
                let len = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-6);
                if let Some((tf, intent)) = self
                    .entities
                    .query_one_mut::<(&mut Transform, &mut MoveIntent)>(id)
                {
                    intent.velocity = Vec3::new(dx / len * 0.05, dy / len * 0.05, dz / len * 0.05);
                    tf.yaw = -(dx.atan2(dz).to_degrees() as f32);
                    tf.dirty = true;
                }
            }
        }
    }

    pub(in crate::server::level) fn steer_happy_ghast(
        &mut self,
        id: EntityId,
        yaw: f32,
        pitch: f32,
    ) {
        if self.happy_ghast_stays_still(id) || !self.happy_ghast_has_harness(id) {
            if let Some(mut intent) = self.entities.get_comp_mut::<MoveIntent>(id) {
                intent.velocity = Vec3::ZERO;
            }
            return;
        }
        let Some((tf, intent, g)) =
            self.entities
                .query_one_mut::<(&mut Transform, &mut MoveIntent, &HappyGhastState)>(id)
        else {
            return;
        };
        let diff = wrap_degrees(yaw - tf.yaw);
        tf.yaw += diff * 0.08;
        tf.pitch = pitch * 0.5;
        tf.dirty = true;
        let axis = |mask: u8| f64::from(u8::from(g.input & mask != 0));
        let strafe = axis(4) - axis(8);
        let fwd_in = axis(1) - axis(2);
        let mut forward = 0.0;
        let mut up = 0.0;
        if fwd_in != 0.0 {
            let p_rad = f64::from(pitch).to_radians();
            let mut fl = p_rad.cos();
            let mut ul = -p_rad.sin();
            if fwd_in < 0.0 {
                fl *= -0.5;
                ul *= -0.5;
            }
            forward = fl;
            up = ul;
        }
        if g.input & 0x10 != 0 {
            up += 0.5;
        }
        let scale = 3.9 * 0.05;
        let y_rad = f64::from(tf.yaw).to_radians();
        intent.velocity = Vec3::new(
            (strafe * y_rad.cos() - forward * y_rad.sin()) * scale,
            up * scale,
            (forward * y_rad.cos() + strafe * y_rad.sin()) * scale,
        );
        intent.jump = false;
    }

    pub(in crate::server::level) fn interact_happy_ghast(
        &mut self,
        player: EntityId,
        id: EntityId,
        hand: i32,
        held: Option<(usize, u32)>,
    ) -> bool {
        if !matches!(hand, 0 | 1) || !self.can_act(player) || !self.in_interaction_range(player, id)
        {
            return true;
        }
        let item_name = held
            .and_then(|(_, item_id)| GameRegistries::global().items.get_key_by_id(item_id))
            .map(ToString::to_string);
        let name = item_name.as_deref().unwrap_or_default();
        if name == "minecraft:lead" {
            return false;
        }
        let is_baby = self.mob_is_baby(id).unwrap_or(false);
        if let Some((slot, _)) = held
            && TagRegistry::global().has_item_tag("minecraft:happy_ghast_food", name)
        {
            let mut used = false;
            if let Some((living, age)) = self
                .entities
                .query_one_mut::<(&mut LivingStats, &mut Ageable)>(id)
            {
                if living.health < living.max_health {
                    living.health = (living.health + 2.0).min(living.max_health);
                    used = true;
                }
                if age.is_baby && !age.age_locked {
                    let step = (age.age_ticks.abs() / 10).max(200);
                    age.age_ticks = (age.age_ticks + step).min(0);
                    age.is_baby = age.age_ticks < 0;
                    used = true;
                }
            }
            if used {
                self.consume_held_item(player, slot);
                self.happy_ghast_sync_age_mode(id);
            }
            return true;
        }
        if is_baby {
            return true;
        }
        let harnessed = self.happy_ghast_has_harness(id);
        if !harnessed
            && let Some((slot, _)) = held
            && TagRegistry::global().has_item_tag("minecraft:harnesses", name)
            && let Some(mut stack) = self.with_player(player, |p| p.inventory.get(slot).clone())
        {
            stack.count = 1;
            if let Some(mut g) = self.entities.get_comp_mut::<HappyGhastState>(id) {
                g.harness = Some(stack.clone());
            }
            self.consume_held_item(player, slot);
            let dim = self.entity_dimension(id);
            self.broadcast_to_observers(
                &dim,
                id,
                false,
                OutboundPacket::new(
                    ids::PLAY_CB_SET_EQUIPMENT,
                    encode_set_equipment(id, &[(6, stack)]),
                ),
            );
            return true;
        }
        let passenger_count = self
            .entities
            .get_comp::<MobMount>(id)
            .map_or(0, |m| m.passenger_count());
        if harnessed
            && passenger_count == 0
            && name == "minecraft:shears"
            && let Some((slot, _)) = held
        {
            let dropped = self
                .entities
                .get_comp_mut::<HappyGhastState>(id)
                .and_then(|mut g| g.harness.take());
            if let Some(stack) = dropped {
                let dim = self.entity_dimension(id);
                if let Some(pos) = self.entity_position(id) {
                    self.spawn_item_entity_in(&dim, stack, pos, 10);
                }
                self.broadcast_to_observers(
                    &dim,
                    id,
                    false,
                    OutboundPacket::new(
                        ids::PLAY_CB_SET_EQUIPMENT,
                        encode_set_equipment(id, &[(6, ItemStack::empty())]),
                    ),
                );
                if self.with_player(player, |p| p.game_mode) != Some(GameMode::Creative) {
                    self.damage_inventory_slot(player, Some(slot), 1);
                }
            }
            return true;
        }
        if harnessed
            && passenger_count < 4
            && self.with_player(player, |p| !p.sneaking) == Some(true)
        {
            self.mount_entity(player, id);
        }
        true
    }
}

impl BrainTickContext<'_> {
    pub(super) fn update_happy_ghast(&mut self, brain: &mut MobBrain) {
        // HappyGhastAi runs ONLY while baby.
        if self.level.mob_is_baby(self.mob_id) != Some(true) {
            return;
        }
        if !brain.has_memory_value(Mem::IsPanicking)
            && !brain.has_memory_value(Mem::TemptingPlayer)
            && !brain.has_memory_value(Mem::WalkTarget)
        {
            let follow_target = brain
                .get_memory(Mem::NearestVisiblePlayer)
                .or_else(|| brain.get_memory(Mem::NearestVisibleAdult))
                .and_then(|v| match v {
                    MemoryValue::Entity(id) => Some(*id),
                    _ => None,
                });
            if let Some(target) = follow_target
                && let Some(pos) = self.level.entity_position(target)
            {
                let d2 = self.mob_pos().distance_squared(pos);
                if (9.0..=256.0).contains(&d2) {
                    brain.set_memory(
                        Mem::WalkTarget,
                        MemoryValue::WalkTarget(BrainWalkTarget {
                            target: BrainPositionTarget::Entity {
                                id: target,
                                track_eye: true,
                            },
                            speed_modifier: 1.1,
                            close_enough_dist: 3,
                        }),
                    );
                }
            }
        }
        brain.set_active_activity_to_first_valid(&[Activity::Panic, Activity::Idle]);
    }
}
