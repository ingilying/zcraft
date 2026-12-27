//! Pistons, sticky pistons (12-block push limit), and Primed TNT entities (Phase 8 Step 7).

use uuid::Uuid;

use super::super::ServerLevel;
use super::super::dimension::{BlockEvent, PistonMove};
use super::interactions::set_prop;
use crate::core::{Aabb, BlockPos, BlockStateTable, Direction, GameRegistries, Identifier, Vec3};
use crate::entity::physics::resolve_block_movement;
use crate::entity::{
    ActivationState, Collider, EntityId, EntityIdentity, EntityKind, GameMode, LivingStats,
    PlayerState, PrimedTntBundle, PrimedTntData, Transform, Velocity,
};

/// Vanilla piston push limit.
pub const MAX_PISTON_PUSH_BLOCKS: usize = 12;

/// Vanilla piston block event IDs (`PistonBaseBlock.TRIGGER_EXTEND` / `TRIGGER_CONTRACT`).
pub const PISTON_EVENT_EXTEND: u8 = 0;
pub const PISTON_EVENT_RETRACT: u8 = 1;

/// Maximum block events executed per dimension in a single tick.
const MAX_BLOCK_EVENTS_PER_TICK: usize = 65_536;

fn dir_to_event_param(dir: Direction) -> u8 {
    match dir {
        Direction::Down => 0,
        Direction::Up => 1,
        Direction::North => 2,
        Direction::South => 3,
        Direction::West => 4,
        Direction::East => 5,
    }
}

fn dir_from_event_param(param: u8) -> Direction {
    match param {
        0 => Direction::Down,
        1 => Direction::Up,
        2 => Direction::North,
        3 => Direction::South,
        4 => Direction::West,
        _ => Direction::East,
    }
}

fn dir_to_facing_str(dir: Direction) -> &'static str {
    match dir {
        Direction::Down => "down",
        Direction::Up => "up",
        Direction::North => "north",
        Direction::South => "south",
        Direction::West => "west",
        Direction::East => "east",
    }
}

fn parse_direction(s: &str) -> Direction {
    match s {
        "down" => Direction::Down,
        "up" => Direction::Up,
        "north" => Direction::North,
        "south" => Direction::South,
        "west" => Direction::West,
        _ => Direction::East,
    }
}

fn moving_piston_state(dir: Direction, sticky: bool) -> Option<u32> {
    crate::core::BlockStateTable::global().state_id(
        "minecraft:moving_piston",
        &[
            ("facing".to_owned(), dir_to_facing_str(dir).to_owned()),
            (
                "type".to_owned(),
                if sticky { "sticky" } else { "normal" }.to_owned(),
            ),
        ],
    )
}

fn is_immovable_block(state_id: u32) -> bool {
    let Some(name) = GameRegistries::global().block_name_from_state(state_id) else {
        return false;
    };
    if matches!(
        name.as_str(),
        "minecraft:bedrock"
            | "minecraft:obsidian"
            | "minecraft:crying_obsidian"
            | "minecraft:respawn_anchor"
            | "minecraft:reinforced_deepslate"
            | "minecraft:end_portal_frame"
            | "minecraft:end_portal"
            | "minecraft:nether_portal"
            | "minecraft:command_block"
            | "minecraft:barrier"
            | "minecraft:chest"
            | "minecraft:trapped_chest"
            | "minecraft:ender_chest"
            | "minecraft:furnace"
            | "minecraft:blast_furnace"
            | "minecraft:smoker"
            | "minecraft:hopper"
            | "minecraft:dispenser"
            | "minecraft:dropper"
            | "minecraft:beacon"
            | "minecraft:enchanting_table"
            | "minecraft:brewing_stand"
            | "minecraft:moving_piston"
            | "minecraft:piston_head"
    ) {
        return true;
    }
    if matches!(
        name.as_str(),
        "minecraft:piston" | "minecraft:sticky_piston"
    ) {
        let props = BlockStateTable::global().properties(state_id);
        if props.iter().any(|(k, v)| k == "extended" && v == "true") {
            return true;
        }
    }
    false
}

impl ServerLevel {
    /// Evaluates a `minecraft:piston` or `minecraft:sticky_piston` at `pos` and queues a
    /// deduplicated vanilla `BlockEvent` (`PISTON_EVENT_EXTEND` / `PISTON_EVENT_RETRACT`) to
    /// execute in the `run_block_events` phase (after chunk ticks, before entity ticks).
    pub(super) async fn update_piston(
        &mut self,
        dim: &str,
        pos: BlockPos,
        state: u32,
        _name: &str,
    ) {
        let table = BlockStateTable::global();
        let props = table.properties(state);
        let facing_str = props
            .iter()
            .find(|(k, _)| k == "facing")
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| "north".to_owned());
        let extended = props.iter().any(|(k, v)| k == "extended" && v == "true");
        let dir = parse_direction(&facing_str);
        let powered = self.redstone_power_at_sync(dim, pos) > 0;

        if powered && !extended {
            if self
                .collect_piston_push_blocks(dim, pos.relative(dir), dir)
                .is_some()
            {
                self.queue_block_event(
                    dim,
                    BlockEvent {
                        pos,
                        block_state_id: state,
                        event_id: PISTON_EVENT_EXTEND,
                        event_param: dir_to_event_param(dir),
                    },
                );
            }
        } else if !powered && extended {
            self.queue_block_event(
                dim,
                BlockEvent {
                    pos,
                    block_state_id: state,
                    event_id: PISTON_EVENT_RETRACT,
                    event_param: dir_to_event_param(dir),
                },
            );
        }
    }

    /// Executes all queued `BlockEvent`s in FIFO order for each dimension (`ServerLevel.runBlockEvents`).
    pub(in crate::server::level) async fn run_block_events(&mut self) {
        let dims: Vec<String> = self.dimensions.keys().cloned().collect();
        for dim in dims {
            let mut processed = 0usize;
            while processed < MAX_BLOCK_EVENTS_PER_TICK {
                let next_event = self
                    .dimensions
                    .get_mut(&dim)
                    .and_then(|d| d.runtime.block_events.pop_front());
                let Some(ev) = next_event else {
                    break;
                };
                processed += 1;
                self.profile
                    .count(crate::server::level::TickPhase::WorldSimulation, 1);

                // Only execute block events in loaded chunks.
                let chunk_loaded = self
                    .dimensions
                    .get(&dim)
                    .is_some_and(|d| d.chunks.get_loaded_sync(ev.pos.chunk_pos()).is_some());
                if !chunk_loaded {
                    continue;
                }

                self.execute_block_event(&dim, ev).await;
            }
        }
    }

    async fn execute_block_event(&mut self, dim: &str, ev: BlockEvent) {
        let current_state = self.get_world_block_sync(dim, ev.pos);
        let Some(name) = GameRegistries::global().block_name_from_state(current_state) else {
            return;
        };
        if matches!(
            name.as_str(),
            "minecraft:piston" | "minecraft:sticky_piston"
        ) {
            self.execute_piston_block_event(dim, ev, current_state, &name)
                .await;
        }
    }

    async fn execute_piston_block_event(
        &mut self,
        dim: &str,
        ev: BlockEvent,
        state: u32,
        name: &str,
    ) {
        let table = BlockStateTable::global();
        let mut props = table.properties(state);
        let dir = dir_from_event_param(ev.event_param);
        let facing_str = dir_to_facing_str(dir).to_owned();
        let extended = props.iter().any(|(k, v)| k == "extended" && v == "true");
        let is_sticky = name == "minecraft:sticky_piston";

        if ev.event_id == PISTON_EVENT_EXTEND && !extended {
            let Some(mut moved) = self.collect_piston_push_blocks(dim, ev.pos.relative(dir), dir)
            else {
                return;
            };
            moved.retain(|(pos, _)| *pos != ev.pos);
            for &(bpos, _) in &moved {
                self.set_world_block_in(dim, bpos, 0).await;
            }
            let moving = moving_piston_state(dir, is_sticky);
            let mut moves = Vec::new();
            for (bpos, bst) in moved {
                let destination = bpos.relative(dir);
                if let Some(ms) = moving {
                    self.set_world_block_in_inner(dim, destination, ms, Some(bst))
                        .await;
                }
                moves.push((bpos, destination, bst));
            }
            let head_type = if is_sticky { "sticky" } else { "normal" };
            if let Some(head_state) = table.state_id(
                "minecraft:piston_head",
                &[
                    ("facing".to_owned(), facing_str),
                    ("type".to_owned(), head_type.to_owned()),
                    ("short".to_owned(), "false".to_owned()),
                ],
            ) {
                let destination = ev.pos.relative(dir);
                if let Some(ms) = moving {
                    self.set_world_block_in_inner(dim, destination, ms, Some(head_state))
                        .await;
                    moves.push((ev.pos, destination, head_state));
                }
            }
            if let Some(dim_runtime) = self.dimensions.get_mut(dim) {
                for (source, destination, moved_state) in moves {
                    dim_runtime.runtime.piston_moves.push(PistonMove {
                        source,
                        destination,
                        moved_state,
                        movement: dir,
                        progress: 0,
                    });
                }
            }
            set_prop(&mut props, "extended", "true".to_owned());
            if let Some(new_piston) = table.state_id(name, &props) {
                self.set_world_block_in(dim, ev.pos, new_piston).await;
            }
        } else if ev.event_id == PISTON_EVENT_RETRACT && extended {
            let head_pos = ev.pos.relative(dir);
            let head_state = self.get_world_block_sync(dim, head_pos);
            if GameRegistries::global()
                .block_name_from_state(head_state)
                .as_deref()
                == Some("minecraft:piston_head")
                || GameRegistries::global().block_name_static_from_state(head_state)
                    == Some("minecraft:moving_piston")
            {
                self.set_world_block_in(dim, head_pos, 0).await;
            }
            if is_sticky {
                let pull_pos = head_pos.relative(dir);
                let pull_dir = dir.opposite();
                let pull_state = self.get_world_block_sync(dim, pull_pos);
                if pull_state != 0
                    && !is_immovable_block(pull_state)
                    && let Some(mut pulled) =
                        self.collect_piston_push_blocks(dim, pull_pos, pull_dir)
                {
                    pulled.retain(|(pos, _)| *pos != ev.pos);
                    for &(bpos, _) in &pulled {
                        self.set_world_block_in(dim, bpos, 0).await;
                    }
                    let moving = moving_piston_state(dir, true);
                    let mut moves = Vec::new();
                    for (bpos, bst) in pulled {
                        let destination = bpos.relative(pull_dir);
                        if let Some(ms) = moving {
                            self.set_world_block_in_inner(dim, destination, ms, Some(bst))
                                .await;
                        }
                        moves.push((bpos, destination, bst));
                    }
                    if let Some(dim_runtime) = self.dimensions.get_mut(dim) {
                        for (source, destination, moved_state) in moves {
                            dim_runtime.runtime.piston_moves.push(PistonMove {
                                source,
                                destination,
                                moved_state,
                                movement: pull_dir,
                                progress: 0,
                            });
                        }
                    }
                }
            }
            set_prop(&mut props, "extended", "false".to_owned());
            if let Some(new_piston) = table.state_id(name, &props) {
                self.set_world_block_in(dim, ev.pos, new_piston).await;
            }
        }
    }

    /// Advances moving piston blocks two half-block steps and pushes entities
    /// intersecting the moving shape. Displacements accumulate per axis.
    pub(in crate::server::level) async fn tick_piston_moves(&mut self) {
        let dims: Vec<String> = self.dimensions.keys().cloned().collect();
        // Mirrors Entity.limitPistonMovement: cumulative piston displacement per
        // entity axis is clamped to ±0.51 within one game tick.
        let mut piston_deltas: std::collections::HashMap<(EntityId, usize), f64> =
            std::collections::HashMap::new();
        for dim in dims {
            let moves = self
                .dimensions
                .get_mut(&dim)
                .map(|d| std::mem::take(&mut d.runtime.piston_moves))
                .unwrap_or_default();
            if moves.is_empty() {
                continue;
            }
            let mut remaining = Vec::new();
            let chunks = self.chunks_for_dimension(&dim);
            for mut mv in moves {
                // A replacement, unload or cancelled extension invalidates the move.
                let Some(handle) = chunks.get_loaded_sync(mv.destination.chunk_pos()) else {
                    continue;
                };
                if handle
                    .read()
                    .expect("chunk lock poisoned")
                    .piston_destinations
                    .get(&mv.destination)
                    != Some(&mv.moved_state)
                {
                    continue;
                }
                // Half-block progress step; vanilla uses two ticks per block.
                let step = mv.movement.step();
                let delta = Vec3::new(
                    f64::from(step.0) * 0.5,
                    f64::from(step.1) * 0.5,
                    f64::from(step.2) * 0.5,
                );
                // Sweep only the leading half of the moving block on this tick.
                // The old destination-wide box pushed entities before contact.
                let progress = f64::from(mv.progress);
                let start = Vec3::new(
                    f64::from(mv.source.x) + delta.x * progress,
                    f64::from(mv.source.y) + delta.y * progress,
                    f64::from(mv.source.z) + delta.z * progress,
                );
                let axis = match mv.movement.axis() {
                    crate::core::Axis::X => 0,
                    crate::core::Axis::Y => 1,
                    crate::core::Axis::Z => 2,
                };
                let amount = [delta.x, delta.y, delta.z][axis];
                let name = GameRegistries::global().block_name_static_from_state(mv.moved_state);
                let honey = name == Some("minecraft:honey_block") && axis != 1;
                let slime = name == Some("minecraft:slime_block");
                let sweeps: Vec<_> = crate::world::BlockCollisionTable::global()
                    .boxes(mv.moved_state)
                    .iter()
                    .map(|b| {
                        let mut lo = [start.x + b[0], start.y + b[1], start.z + b[2]];
                        let mut hi = [start.x + b[3], start.y + b[4], start.z + b[5]];
                        if amount > 0. {
                            lo[axis] = hi[axis];
                            hi[axis] += amount;
                        } else {
                            hi[axis] = lo[axis];
                            lo[axis] += amount;
                        }
                        Aabb::new(lo[0], lo[1], lo[2], hi[0], hi[1], hi[2])
                    })
                    .collect();
                let carry_box = Aabb::new(
                    start.x,
                    start.y + 0.9374,
                    start.z,
                    start.x + 1.,
                    start.y + 2.,
                    start.z + 1.,
                );
                for (ident, tf, col, living, player, velocity) in self.entities.query_mut::<(
                    &EntityIdentity,
                    &mut Transform,
                    &Collider,
                    Option<&LivingStats>,
                    Option<&PlayerState>,
                    Option<&mut Velocity>,
                )>() {
                    if ident.dimension != dim
                        || living.is_some_and(|l| l.dead)
                        || player.is_some_and(|p| p.game_mode == GameMode::Spectator)
                    {
                        continue;
                    }
                    let body = col.bounding_box(tf.position);
                    let depth = sweeps
                        .iter()
                        .filter(|s| body.intersects(s))
                        .map(|s| {
                            if amount > 0. {
                                [
                                    s.max_x - body.min_x,
                                    s.max_y - body.min_y,
                                    s.max_z - body.min_z,
                                ][axis]
                            } else {
                                [
                                    body.max_x - s.min_x,
                                    body.max_y - s.min_y,
                                    body.max_z - s.min_z,
                                ][axis]
                            }
                        })
                        .fold(0.0_f64, f64::max);
                    let amount = if depth > 0. {
                        if slime
                            && player.is_none()
                            && let Some(velocity) = velocity
                        {
                            match axis {
                                0 => velocity.0.x = amount.signum(),
                                1 => velocity.0.y = amount.signum(),
                                _ => velocity.0.z = amount.signum(),
                            }
                        }
                        amount.signum() * (depth.min(0.5) + 0.01)
                    } else if honey
                        && tf.on_ground
                        && body.intersects(&carry_box)
                        && (start.x..=start.x + 1.).contains(&tf.position.x)
                        && (start.z..=start.z + 1.).contains(&tf.position.z)
                    {
                        amount
                    } else {
                        continue;
                    };
                    let entry = piston_deltas.entry((ident.id, axis)).or_insert(0.0);
                    let clamped = (*entry + amount).clamp(-0.51, 0.51);
                    let applied = clamped - *entry;
                    *entry = clamped;
                    let mut push = Vec3::ZERO;
                    match axis {
                        0 => push.x = applied,
                        1 => push.y = applied,
                        _ => push.z = applied,
                    }
                    let push = resolve_block_movement(body, push, 0., tf.on_ground, |p| {
                        super::block_sync_in(&self.dimensions, &self.chunks, &dim, p)
                    })
                    .delta;
                    tf.position = Vec3::new(
                        tf.position.x + push.x,
                        tf.position.y + push.y,
                        tf.position.z + push.z,
                    );
                    tf.dirty = true;
                }

                mv.progress += 1;
                if mv.progress >= 2 {
                    self.set_world_block_in(&dim, mv.destination, mv.moved_state)
                        .await;
                } else {
                    remaining.push(mv);
                }
            }
            if let Some(d) = self.dimensions.get_mut(&dim) {
                d.runtime.piston_moves.extend(remaining);
            }
        }
    }

    /// Collects all blocks moved by a piston push/pull starting at `start` along `dir`,
    /// supporting `slime_block` and `honey_block` sticky clusters up to `MAX_PISTON_PUSH_BLOCKS`.
    fn collect_piston_push_blocks(
        &self,
        dim: &str,
        start: BlockPos,
        dir: Direction,
    ) -> Option<Vec<(BlockPos, u32)>> {
        let mut collected: Vec<(BlockPos, u32)> = Vec::new();
        let mut visited: std::collections::HashSet<BlockPos> = std::collections::HashSet::new();
        let mut queue: std::collections::VecDeque<BlockPos> = std::collections::VecDeque::new();

        let start_st = self.get_world_block_sync(dim, start);
        if start_st == 0 {
            return Some(collected);
        }
        queue.push_back(start);

        while let Some(pos) = queue.pop_front() {
            if !visited.insert(pos) {
                continue;
            }
            let st = self.get_world_block_sync(dim, pos);
            if st == 0 {
                continue;
            }
            if is_immovable_block(st) || collected.len() >= MAX_PISTON_PUSH_BLOCKS {
                return None;
            }
            collected.push((pos, st));

            // Next block in push direction must also be pushed if non-air.
            let forward = pos.relative(dir);
            if self.get_world_block_sync(dim, forward) != 0 && !visited.contains(&forward) {
                queue.push_back(forward);
            }

            // Slime and honey blocks stick to all 6 neighbors (except slime <-> honey).
            let name = GameRegistries::global().block_name_from_state(st);
            let is_slime = name.as_deref() == Some("minecraft:slime_block");
            let is_honey = name.as_deref() == Some("minecraft:honey_block");
            if is_slime || is_honey {
                for ndir in Direction::ALL {
                    let nb = pos.relative(ndir);
                    if visited.contains(&nb) {
                        continue;
                    }
                    let nst = self.get_world_block_sync(dim, nb);
                    if nst == 0 {
                        continue;
                    }
                    let nname = GameRegistries::global().block_name_from_state(nst);
                    if (is_slime && nname.as_deref() == Some("minecraft:honey_block"))
                        || (is_honey && nname.as_deref() == Some("minecraft:slime_block"))
                    {
                        continue;
                    }
                    queue.push_back(nb);
                }
            }
        }
        Some(collected)
    }

    /// Converts a TNT block at `pos` into a `PrimedTnt` entity with `fuse_ticks` countdown.
    pub async fn prime_tnt(
        &mut self,
        dim: &str,
        pos: BlockPos,
        source_id: Option<EntityId>,
        fuse_ticks: u16,
    ) -> EntityId {
        self.set_world_block_in(dim, pos, 0).await;
        let eid = self
            .next_entity_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let regs = GameRegistries::global();
        let entity_type_id = Identifier::parse("minecraft:tnt")
            .ok()
            .and_then(|id| regs.entity_types.id_of(&id))
            .unwrap_or(0);
        let spawn_pos = Vec3::new(
            f64::from(pos.x) + 0.5,
            f64::from(pos.y),
            f64::from(pos.z) + 0.5,
        );
        let vel = Vec3::new(0.0, 0.2, 0.0);
        let uuid = Uuid::new_v4();
        self.entities.spawn_bundle(
            eid,
            uuid,
            PrimedTntBundle {
                identity: EntityIdentity {
                    id: eid,
                    uuid,
                    entity_type_id,
                    kind: EntityKind::PrimedTnt,
                    dimension: dim.to_owned(),
                },
                transform: Transform::new(spawn_pos, 0.0, 0.0, false),
                velocity: Velocity(vel),
                collider: Collider::new(0.49, 0.98),
                activation: ActivationState::default(),
                primed_tnt: PrimedTntData {
                    fuse_ticks,
                    source_id,
                },
            },
        );
        self.track_spawned_entity(dim, eid);
        eid
    }

    /// Ticks all active `PrimedTnt` entities (gravity, fuse countdown, explosion + chain ignition).
    pub(in crate::server::level) async fn tick_primed_tnt(&mut self) {
        let mut detonations: Vec<(EntityId, String, Vec3, Option<EntityId>)> = Vec::new();

        {
            let dimensions = &self.dimensions;
            let fallback_chunks = &self.chunks;
            let (world, cmd, pending_despawns) = self.entities.split_mut();

            for (handle, (ident, tf, velocity, col, tnt)) in world.query_mut::<(
                hecs::Entity,
                (
                    &EntityIdentity,
                    &mut Transform,
                    &mut Velocity,
                    &Collider,
                    &mut PrimedTntData,
                ),
            )>() {
                self.profile.count(crate::server::level::TickPhase::Tnt, 1);
                let dim = &ident.dimension;
                let pos = tf.position;
                let mut vel = velocity.0;
                // PrimedTnt applies gravity before moving, then air drag and a ground bounce.
                vel.y -= 0.04;
                let res =
                    resolve_block_movement(col.bounding_box(pos), vel, 0., tf.on_ground, |p| {
                        super::block_sync_in(dimensions, fallback_chunks, dim, p)
                    });
                let new_pos = Vec3::new(
                    pos.x + res.delta.x,
                    pos.y + res.delta.y,
                    pos.z + res.delta.z,
                );
                let want_x = vel.x;
                let want_z = vel.z;
                if res.horizontal_collision {
                    if (res.delta.x - want_x).abs() > 1e-9 {
                        vel.x = 0.0;
                    }
                    if (res.delta.z - want_z).abs() > 1e-9 {
                        vel.z = 0.0;
                    }
                }
                if res.vertical_collision {
                    vel.y = 0.0;
                }
                let drag = f64::from(0.98_f32);
                vel = Vec3::new(vel.x * drag, vel.y * drag, vel.z * drag);
                if res.on_ground {
                    vel = Vec3::new(vel.x * 0.7, vel.y * -0.5, vel.z * 0.7);
                }

                tf.position = new_pos;
                tf.on_ground = res.on_ground;
                velocity.0 = vel;
                tf.dirty = true;
                if tnt.fuse_ticks <= 1 {
                    cmd.despawn(handle);
                    pending_despawns.push(ident.id);
                    detonations.push((ident.id, dim.clone(), new_pos, tnt.source_id));
                } else {
                    tnt.fuse_ticks -= 1;
                }
            }
        }
        self.entities.flush_commands();

        for (eid, dim, pos, source_id) in detonations {
            self.untrack_and_notify_removed(&dim, &[eid]);
            // Chain-ignite nearby TNT blocks before explosion removes them.
            let center_bp = pos.block_pos();
            let mut chain_tnt: Vec<BlockPos> = Vec::new();
            for dx in -4..=4 {
                for dy in -4..=4 {
                    for dz in -4..=4 {
                        let p = center_bp.offset(dx, dy, dz);
                        let st = self.get_world_block_sync(&dim, p);
                        if GameRegistries::global()
                            .block_name_from_state(st)
                            .as_deref()
                            == Some("minecraft:tnt")
                        {
                            chain_tnt.push(p);
                        }
                    }
                }
            }
            for p in chain_tnt {
                self.prime_tnt(&dim, p, source_id, 15).await;
            }
            self.trigger_explosion(&dim, source_id, pos, 4.0, true)
                .await;
        }
    }
}
