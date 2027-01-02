use super::*;
use crate::entity::aquatic::{DolphinState, SquidState};
use crate::entity::physics::is_water;

impl ServerLevel {
    pub(in crate::server::level) fn marine_sync(&self, id: EntityId, entry: (u8, EntityDataValue)) {
        if let Ok(body) = encode_set_entity_data(id, &[entry]) {
            self.broadcast_to_observers(
                &self.entity_dimension(id),
                id,
                false,
                OutboundPacket::new(ids::PLAY_CB_SET_ENTITY_DATA, body),
            );
        }
    }
    pub(in crate::server::level) fn marine_event(&self, id: EntityId, event: u8) {
        self.broadcast_to_observers(
            &self.entity_dimension(id),
            id,
            false,
            OutboundPacket::new(
                ids::PLAY_CB_ENTITY_EVENT,
                crate::protocol::packets::encode_entity_event(id, event),
            ),
        );
    }
    pub(in crate::server::level) fn marine_sound(&self, id: EntityId, name: &str) {
        if let Some(sound) = GameplayTables::global().sound_event_id(name)
            && let Some(p) = self.entity_position(id)
        {
            self.broadcast_within_range_in_dimension(
                &self.entity_dimension(id),
                p,
                -1,
                256.,
                OutboundPacket::new(
                    ids::PLAY_CB_SOUND,
                    crate::protocol::packets::encode_sound(sound, 6, p, 1., 1., 0),
                ),
            );
        }
    }
    fn marine_particle(&self, id: EntityId, name: &str, p: Vec3, dir: [f32; 3]) {
        if let Some(particle) = GameplayTables::global().particle_type_id(name) {
            self.broadcast_within_range_in_dimension(
                &self.entity_dimension(id),
                p,
                -1,
                1024.,
                OutboundPacket::new(
                    ids::PLAY_CB_LEVEL_PARTICLES,
                    encode_level_particles(false, false, p, dir, 0.1, 0, particle as i32),
                ),
            );
        }
    }
    pub(in crate::server::level) fn squid_ink(&mut self, id: EntityId, attacker: Option<EntityId>) {
        let source = attacker.filter(|&a| a != id && self.entity_living(a).is_some());
        let Some((tf, core, s, combat)) =
            self.entities
                .query_one_mut::<(&Transform, &MobCore, &mut SquidState, &mut MobCombatTarget)>(id)
        else {
            return;
        };
        if let Some(a) = source {
            combat.hurt_by_target = Some(a);
            combat.hurt_by_ticks = 100;
        }
        if combat.hurt_by_target.is_none() {
            return;
        }
        let glow = core.mob_kind == MobKind::GlowSquid;
        let p = tf.position;
        let (sin, cos) = tf.yaw.to_radians().sin_cos();
        if glow {
            s.dark = 100;
            self.marine_sync(id, (17, EntityDataValue::VarInt(100)));
        }
        self.marine_sound(
            id,
            if glow {
                "minecraft:entity.glow_squid.squirt"
            } else {
                "minecraft:entity.squid.squirt"
            },
        );
        let mut rng = LegacyRandomSource::new(self.current_tick as i64 ^ id as i64);
        let scale = if self.mob_is_baby(id) == Some(true) {
            0.1
        } else {
            0.3
        };
        for _ in 0..30 {
            let x = rng.next_f32() * 0.6 - 0.3;
            let z = rng.next_f32() * 0.6 - 0.3;
            let power = scale + rng.next_f32() * 2.;
            self.marine_particle(
                id,
                if glow {
                    "minecraft:glow_squid_ink"
                } else {
                    "minecraft:squid_ink"
                },
                Vec3::new(p.x, p.y - 0.5, p.z),
                [
                    (x * cos - z * sin) * power,
                    -power,
                    (x * sin + z * cos) * power,
                ],
            );
        }
    }
    pub(super) fn squid_attacker(&self, id: EntityId, pos: Vec3) -> Option<Vec3> {
        let attacker = self
            .entities
            .get_comp::<MobCombatTarget>(id)?
            .hurt_by_target?;
        let p = self.entity_position(attacker)?;
        (self.entity_dimension(id) == self.entity_dimension(attacker)
            && self.entity_health(attacker)? > 0.
            && pos.distance_squared(p) < 100.)
            .then_some(p)
    }
    // Squid.aiStep updates the velocity *after* travel, for the next tick.
    pub(super) fn squid_step(&mut self, id: EntityId, full: bool, rng: &mut LegacyRandomSource) {
        let Some(p) = self.entity_position(id) else {
            return;
        };
        let dim = self.entity_dimension(id);
        let Some(col) = self.entities.get_comp::<Collider>(id).map(|c| *c) else {
            return;
        };
        let wet = body_fluid(col.bounding_box(p), |b| self.get_world_block_sync(&dim, b)).water();
        let attacker = self.squid_attacker(id, p);
        let flee = attacker.and_then(|a| {
            let delta = Vec3::new(p.x - a.x, p.y - a.y, p.z - a.z);
            let block = self.get_world_block_sync(
                &dim,
                Vec3::new(p.x + delta.x, p.y + delta.y, p.z + delta.z).block_pos(),
            );
            if !is_water(block) && block != 0 {
                return None;
            }
            // Paper discards normalize()'s return value, preserving distance.
            let factor = (3. - (delta.length_squared().sqrt() - 5.).max(0.) / 5.) / 20.;
            Some(Vec3::new(
                delta.x * factor,
                if block == 0 { 0. } else { delta.y * factor },
                delta.z * factor,
            ))
        });
        let Some((tf, core, s, vel, controls)) = self.entities.query_one_mut::<(
            &mut Transform,
            &MobCore,
            &mut SquidState,
            &mut Velocity,
            &mut MobControls,
        )>(id) else {
            return;
        };
        let running = |goal| {
            core.aware
                && !core.no_ai
                && core
                    .goal_selector
                    .is_running_in(mob_goal_definitions(core.mob_kind), goal)
        };
        if full && running(MobGoal::SquidRandom) {
            if core.no_action_ticks > 100 {
                s.movement = Vec3::ZERO;
            } else if rng.next_u32_bounded(reduced_tick_delay(50)) == 0
                || !wet
                || s.movement.length_squared() < 1e-5
            {
                let angle = rng.next_f32() * std::f32::consts::TAU;
                s.movement = Vec3::new(
                    (angle.cos() * 0.2) as f64,
                    (-0.1 + rng.next_f32() * 0.2) as f64,
                    (angle.sin() * 0.2) as f64,
                );
            }
        }
        if running(MobGoal::SquidFlee) {
            s.flee_ticks += 1;
            if let Some(m) = flee {
                s.movement = m;
            }
        } else {
            s.flee_ticks = 0;
        }
        if s.speed == 0. {
            s.speed = 0.2 / (rng.next_f32() + 1.);
        }
        s.phase += s.speed;
        let sync = s.phase > std::f32::consts::TAU;
        if sync {
            s.phase -= std::f32::consts::TAU;
            if rng.next_u32_bounded(10) == 0 {
                s.speed = 0.2 / (rng.next_f32() + 1.);
            }
        }
        if wet {
            if s.phase >= std::f32::consts::PI {
                vel.0 = Vec3::new(vel.0.x * 0.9, vel.0.y * 0.9, vel.0.z * 0.9);
            } else if s.phase > std::f32::consts::PI * 0.75 {
                vel.0 = s.movement;
            }
            controls.body_yaw +=
                (-(vel.0.x.atan2(vel.0.z).to_degrees() as f32) - controls.body_yaw) * 0.1;
            tf.yaw = controls.body_yaw;
            tf.dirty = true;
        } else {
            vel.0 = Vec3::new(0., (vel.0.y - 0.08) * 0.98, 0.);
        }
        let bubble = s.flee_ticks % 10 == 5;
        if s.dark > 0 {
            s.dark -= 1;
            let dark = s.dark;
            self.marine_sync(id, (17, EntityDataValue::VarInt(dark)));
        }
        if sync {
            self.marine_event(id, 19);
        }
        if bubble {
            self.marine_particle(id, "minecraft:bubble", p, [0.; 3]);
        }
    }
}

fn direction(yaw: f32) -> (i32, i32) {
    match ((yaw / 90.).round() as i32).rem_euclid(4) {
        0 => (0, 1),
        1 => (-1, 0),
        2 => (0, -1),
        _ => (1, 0),
    }
}

impl ServerLevel {
    fn dolphin_treasure(&self, dim: &str, origin: BlockPos) -> Option<BlockPos> {
        let chunks = self.chunks_for_dimension(dim);
        let mut best = None;
        let center = origin.chunk_pos();
        for chunk in chunks.loaded_positions_sync() {
            if chunk.x.abs_diff(center.x) > 50 || chunk.z.abs_diff(center.z) > 50 {
                continue;
            }
            let Some(handle) = chunks.get_loaded_sync(chunk) else {
                continue;
            };
            let c = handle.read().expect("chunk lock poisoned");
            for (name, b) in c.structure_starts() {
                if !crate::core::TagRegistry::global().has_tag(
                    "worldgen/structure",
                    "minecraft:dolphin_located",
                    name,
                ) {
                    continue;
                }
                let x = i32::midpoint(b.min_x, b.max_x);
                let z = i32::midpoint(b.min_z, b.max_z);
                let key = (
                    u128::from(x.abs_diff(origin.x)).pow(2)
                        + u128::from(z.abs_diff(origin.z)).pow(2),
                    x,
                    z,
                );
                if best.is_none_or(|old| key < old) {
                    best = Some(key);
                }
            }
        }
        best.map(|(_, x, z)| BlockPos::new(x, origin.y, z))
    }

    pub(super) fn dolphin_can_use(
        &self,
        i: &ActionGoalInputs<'_>,
        goal: MobGoal,
        running: bool,
        rng: &mut LegacyRandomSource,
    ) -> bool {
        let id = i.mob_id;
        let Some(mut d) = self.entities.get_comp_mut::<DolphinState>(id) else {
            return false;
        };
        let air = self
            .entities
            .get_comp::<LivingStats>(id)
            .map_or(4800, |l| l.air_supply);
        let block = |p| self.get_world_block_sync(i.dim, p);
        match goal {
            MobGoal::BreathAir => air < 140,
            MobGoal::FindWater => i.on_ground && !is_water(block(i.pos.block_pos())),
            MobGoal::DolphinTreasure => {
                if !running {
                    return d.fed && air >= 100;
                }
                if d.treasure.is_none_or(|p| {
                    (p.x as f64 + 0.5 - i.pos.x).hypot(p.z as f64 + 0.5 - i.pos.z) < 4.
                }) {
                    d.fed = false;
                    d.treasure = None;
                    self.marine_sync(id, (17, EntityDataValue::Boolean(false)));
                    return false;
                }
                air >= 100
            }
            MobGoal::SwimWithPlayer => {
                if running {
                    return d.swimmer.is_some_and(|p| {
                        self.entities.player(p).is_some_and(|s| s.swimming)
                            && self.entity_dimension(p) == i.dim
                            && self
                                .entity_position(p)
                                .is_some_and(|v| v.distance_squared(i.pos) < 256.)
                    });
                }
                let player = self
                    .entities
                    .query::<(&EntityIdentity, &Transform, &PlayerState, &LivingStats)>()
                    .iter()
                    .filter(|(e, t, p, l)| {
                        e.dimension == i.dim
                            && !l.dead
                            && p.game_mode != GameMode::Spectator
                            && t.position.distance_squared(i.pos) <= 100.
                    })
                    .min_by(|a, b| {
                        a.1.position
                            .distance_squared(i.pos)
                            .total_cmp(&b.1.position.distance_squared(i.pos))
                    })
                    .and_then(|(e, _, p, _)| {
                        (p.swimming && self.mob_target(id).flatten() != Some(e.id)).then_some(e.id)
                    });
                d.swimmer = player;
                player.is_some()
            }
            MobGoal::DolphinJump => {
                let Some(tf) = self.entity_transform(id) else {
                    return false;
                };
                if running {
                    let y = self.entity_velocity(id).unwrap_or_default().y;
                    return !i.on_ground
                        && (y * y >= 0.03
                            || tf.pitch == 0.
                            || tf.pitch.abs() >= 10.
                            || !i.in_water);
                }
                if rng.next_u32_bounded(reduced_tick_delay(10)) != 0 {
                    return false;
                }
                let (x, z) = direction(tf.yaw);
                [0, 1, 4, 5, 6, 7].into_iter().all(|n| {
                    let p = i.pos.block_pos().offset(x * n, 0, z * n);
                    let st = block(p);
                    is_water(st)
                        && !GameRegistries::global()
                            .block_name_static_from_state(st)
                            .is_some_and(|name| {
                                crate::core::TagRegistry::global()
                                    .has_block_tag("minecraft:blocks_dolphin_jump", name)
                            })
                        && block(p.offset(0, 1, 0)) == 0
                        && block(p.offset(0, 2, 0)) == 0
                })
            }
            MobGoal::DolphinItem => {
                if self.current_tick < d.cooldown {
                    return false;
                }
                d.item = self
                    .entities
                    .query::<(&EntityIdentity, &Transform, &crate::entity::ItemEntityData)>()
                    .iter()
                    .find(|(e, t, it)| {
                        e.dimension == i.dim
                            && it.pickup_delay_ticks == 0
                            && !it.stack.is_empty()
                            && t.position.distance_squared(i.pos) <= 64.
                            && is_water(block(t.position.block_pos()))
                    })
                    .map(|(e, _, _)| e.id);
                d.item.is_some()
            }
            MobGoal::DolphinPlay => self
                .entities
                .get_comp::<HandEquipment>(id)
                .is_some_and(|h| !h.main_hand.is_empty()),
            MobGoal::FollowBoat | MobGoal::FollowNautilus => {
                let slot = usize::from(goal == MobGoal::FollowNautilus);
                let mut rider = None;
                for (e, t, p) in self
                    .entities
                    .query::<(&EntityIdentity, &Transform, &PlayerState)>()
                    .iter()
                {
                    let Some(v) = p.riding_vehicle_id else {
                        continue;
                    };
                    if e.dimension != i.dim
                        || (running && d.riders[slot] != Some(e.id))
                        || (!running && t.position.distance_squared(i.pos) > 25.)
                    {
                        continue;
                    }
                    let vehicle = self.entities.get_comp::<VehicleData>(v);
                    let boat = vehicle.as_ref().is_some_and(|b| {
                        b.kind == VehicleKind::Boat && b.passenger_id == Some(e.id)
                    });
                    let nautilus = self.mob_kind(v).is_some_and(|k| {
                        matches!(
                            k.entity_type_name(),
                            "minecraft:nautilus" | "minecraft:zombie_nautilus"
                        )
                    });
                    if !(if slot == 0 { boat } else { nautilus }) {
                        continue;
                    }
                    if vehicle.is_some_and(|b| {
                        b.input_forward || b.input_backward || b.input_left || b.input_right
                    }) || self
                        .entity_velocity(v)
                        .is_some_and(|m| m.x.hypot(m.z) > 0.001)
                    {
                        rider = Some(e.id);
                        break;
                    }
                }
                d.riders[slot] = rider;
                if !running {
                    d.ahead[slot] = false;
                    d.repath[slot] = 0;
                }
                rider.is_some()
            }
            MobGoal::AvoidGuardian => {
                if running {
                    return self.active_block_goal(id).is_some();
                }
                let Some(threat) = self
                    .entities
                    .query::<(&EntityIdentity, &Transform, &LivingStats)>()
                    .iter()
                    .filter(|(e, t, l)| {
                        e.dimension == i.dim
                            && !l.dead
                            && t.position.distance_squared(i.pos) < 64.
                            && GameRegistries::global()
                                .entity_types
                                .get_key_by_id(e.entity_type_id)
                                .is_some_and(|key| {
                                    matches!(key.path(), "guardian" | "elder_guardian")
                                })
                            && BlockCollisionTable::global().clear_ray(i.eye, t.position, block)
                    })
                    .map(|(_, t, _)| t.position)
                    .min_by(|a, b| {
                        a.distance_squared(i.pos)
                            .total_cmp(&b.distance_squared(i.pos))
                    })
                else {
                    return false;
                };
                let mut cache = OwnedChunkReadCache::new(self.chunks_for_dimension(i.dim));
                d.guardian = swim_destination(&mut cache, i.pos, rng, 16, 7, Some(threat));
                d.guardian.is_some()
            }
            _ => false,
        }
    }

    pub(super) fn dolphin_step(
        &mut self,
        id: EntityId,
        dim: &str,
        pos: Vec3,
        full: bool,
        rng: &mut LegacyRandomSource,
    ) -> Option<(BlockPos, f64)> {
        let running = |goal| self.mob_is_goal_running(id, goal);
        let breath = running(MobGoal::BreathAir);
        let water = running(MobGoal::FindWater);
        let treasure = running(MobGoal::DolphinTreasure);
        let swim = running(MobGoal::SwimWithPlayer);
        let jump = running(MobGoal::DolphinJump);
        let take = running(MobGoal::DolphinItem);
        let play = running(MobGoal::DolphinPlay);
        let avoid = running(MobGoal::AvoidGuardian);
        let follow = [
            running(MobGoal::FollowBoat),
            running(MobGoal::FollowNautilus),
        ];
        let mut d = self.entities.get_comp::<DolphinState>(id).map(|s| *s)?;
        let origin = pos.block_pos();
        let mut path = None;
        if breath {
            let mut air = None;
            'search: for dy in 0..=8 {
                for z in -1..=1 {
                    for x in -1..=1 {
                        let p = origin.offset(x, dy, z);
                        let st = self.get_world_block_sync(dim, p);
                        if st == 0
                            || GameRegistries::global().block_name_static_from_state(st)
                                == Some("minecraft:bubble_column")
                        {
                            air = Some(p);
                            break 'search;
                        }
                    }
                }
            }
            let target = air.unwrap_or(origin.offset(0, 8, 0));
            path = Some((target, 1.));
            if let Some(v) = self.entities.query_one_mut::<&mut Velocity>(id) {
                v.0.y = (v.0.y + 0.04).min(0.3);
            }
        } else if treasure {
            if d.treasure.is_none() {
                d.treasure = self.dolphin_treasure(dim, origin);
                if d.treasure.is_some() {
                    self.marine_event(id, 38);
                }
            }
            if let Some(p) = d.treasure {
                let dx = (p.x - origin.x) as f64;
                let dz = (p.z - origin.z) as f64;
                let dist = dx.hypot(dz).max(1.);
                for n in (1..=16.min(dist as i32)).rev() {
                    let goal = origin.offset(
                        (dx * n as f64 / dist).round() as i32,
                        0,
                        (dz * n as f64 / dist).round() as i32,
                    );
                    if is_water(self.get_world_block_sync(dim, goal)) {
                        path = Some((goal, 1.3));
                        break;
                    }
                }
                if path.is_none() {
                    d.treasure = None;
                }
            }
        } else if swim
            && let Some(player) = d.swimmer
            && let Some(p) = self.entity_position(player)
        {
            if full && (d.grant_grace || rng.next_u32_bounded(6) == 0) {
                self.apply_effect(player, "minecraft:dolphins_grace", 100, 0);
                d.grant_grace = false;
            }
            if let Some((controls, nav)) = self
                .entities
                .query_one_mut::<(&mut MobControls, &mut MobNavigation)>(id)
            {
                controls.look_control.set_look_at_default(p);
                if pos.distance_squared(p) < 6.25 {
                    nav.stop();
                } else {
                    path = Some((p.block_pos(), 4.));
                }
            }
        } else if jump {
            if let Some((tf, v, nav)) =
                self.entities
                    .query_one_mut::<(&mut Transform, &mut Velocity, &mut MobNavigation)>(id)
            {
                if d.launch {
                    d.launch = false;
                    let (x, z) = direction(tf.yaw);
                    v.0.x += x as f64 * 0.6;
                    v.0.z += z as f64 * 0.6;
                    v.0.y += 0.7;
                    nav.stop();
                }
                tf.pitch = (-v.0.y).atan2(v.0.x.hypot(v.0.z)).to_degrees() as f32;
            }
        } else if take
            && let Some(item) = d.item
            && let Some(p) = self.entity_position(item)
        {
            path = Some((p.block_pos(), 1.2));
            if self.level_data.mob_griefing
                && pos.distance_squared(p) < 1.5
                && self
                    .entities
                    .get_comp::<HandEquipment>(id)
                    .is_some_and(|h| h.main_hand.is_empty())
                && let Some(stack) = self
                    .entities
                    .get_comp::<crate::entity::ItemEntityData>(item)
                    .map(|it| it.stack.clone())
                && self.remove_entity(item)
            {
                self.set_mob_main_hand(id, stack);
                self.marine_sound(id, "minecraft:entity.dolphin.play");
            }
        } else if avoid {
            path = d.guardian.map(|p| (p, 1.));
        }
        if play
            && full
            && let Some(stack) = self
                .entities
                .get_comp::<HandEquipment>(id)
                .map(|h| h.main_hand.clone())
                .filter(|s| !s.is_empty())
            && let Some(tf) = self.entity_transform(id)
        {
            let (sy, cy) = tf.yaw.to_radians().sin_cos();
            let (sp, cp) = tf.pitch.to_radians().sin_cos();
            let angle = rng.next_f32() * std::f32::consts::TAU;
            let noise = rng.next_f32() * 0.02;
            let v = Vec3::new(
                (-0.3 * sy * cp + angle.cos() * noise) as f64,
                (0.45 * sp) as f64,
                (0.3 * cy * cp + angle.sin() * noise) as f64,
            );
            if self.spawn_moving_item(dim, stack, pos, v, 40).is_some() {
                self.set_mob_main_hand(id, ItemStack::empty());
                d.cooldown = self.current_tick + u64::from(rng.next_u32_bounded(100));
            }
        }
        if water && full {
            let mut found = None;
            'wet: for z in -2..=2 {
                for y in -2..=0 {
                    for x in -2..=2 {
                        let p = origin.offset(x, y, z);
                        if is_water(self.get_world_block_sync(dim, p)) {
                            found = Some(p);
                            break 'wet;
                        }
                    }
                }
            }
            if let Some((v, tf)) = self
                .entities
                .query_one_mut::<(&mut Velocity, &mut Transform)>(id)
            {
                if let Some(p) = found {
                    let a = ((p.z - origin.z) as f64).atan2((p.x - origin.x) as f64);
                    v.0.x += a.cos() * 0.2;
                    v.0.z += a.sin() * 0.2;
                } else {
                    v.0.x += rng.next_f64() * 0.4 - 0.2;
                    v.0.z += rng.next_f64() * 0.4 - 0.2;
                }
                v.0.y += 0.5;
                tf.on_ground = false;
            }
        }
        for (slot, active) in follow.into_iter().enumerate() {
            if !active || !full || path.is_some() {
                continue;
            }
            d.repath[slot] = d.repath[slot].saturating_sub(1);
            if d.repath[slot] == 0
                && let Some(tf) = d.riders[slot].and_then(|r| self.entity_transform(r))
            {
                let (x, z) = direction(tf.yaw);
                let dist = tf.position.distance_squared(pos);
                let ahead = d.ahead[slot];
                let n = if ahead { 10 } else { -1 };
                path = Some((tf.position.block_pos().offset(x * n, -1, z * n), 1.));
                d.ahead[slot] = if ahead { dist <= 144. } else { dist < 16. };
                d.repath[slot] = if ahead == d.ahead[slot] { 5 } else { 0 };
            }
        }
        *self.entities.get_comp_mut::<DolphinState>(id)? = d;
        path
    }
}
