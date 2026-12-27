//! Brigadier-style command tree, OP permission enforcement, `ClientboundCommandsPacket`
//! serialization, and built-in command execution.
//!
//! Runs lock-free inside `ServerLevel`'s 20 TPS tick loop.

use crate::core::{BlockPos, GameRegistries, TICKS_PER_SECOND, Vec3};
use crate::entity::{
    EntityId, EntityIdentity, GameMode, LivingStats, MobKind, PlayerState, Transform,
};
use crate::protocol::PacketWriter;
use crate::protocol::packets::{
    encode_game_event, encode_player_info_gamemode, encode_set_time, encode_system_chat, ids,
};
use crate::world::normalize_dimension_id;

use super::level::{OutboundPacket, ServerLevel};

/// Minimum permission levels mirroring vanilla `op-permission-level`.
pub mod permission {
    pub const ALL: u8 = 0;
    pub const GAMEMASTER: u8 = 2;
    pub const ADMIN: u8 = 4;
}

/// Brigadier argument parser types (`BuiltInRegistries.COMMAND_ARGUMENT_TYPE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgParser {
    /// `brigadier:double` (id 2, flags = 0)
    Double,
    /// `brigadier:string` (id 5, SINGLE_WORD = 0)
    SingleWord,
}

#[derive(Debug, Clone)]
enum NodeKind {
    Root,
    Literal { name: String, min_perm: u8 },
    Argument { name: String, parser: ArgParser },
}

#[derive(Debug, Clone)]
struct CommandNode {
    kind: NodeKind,
    executable: bool,
    children: Vec<usize>,
}

/// Brigadier-compatible command graph serialized into `ClientboundCommandsPacket` (`id = 16`).
#[derive(Debug, Clone)]
pub struct CommandTree {
    nodes: Vec<CommandNode>,
}

impl CommandTree {
    /// Builds the default ZCraft built-in command tree.
    pub fn build_default() -> Self {
        let mut tree = Self {
            nodes: vec![CommandNode {
                kind: NodeKind::Root,
                executable: false,
                children: Vec::new(),
            }],
        };

        // /tps, /perf
        tree.add_literal(0, "tps", true, permission::ALL);
        tree.add_literal(0, "perf", true, permission::ALL);

        // /seed
        tree.add_literal(0, "seed", true, permission::GAMEMASTER);

        // /tp <x> <y> <z> | /tp <dimension> [<x> <y> <z>] | /tp <player>
        let tp = tree.add_literal(0, "tp", false, permission::GAMEMASTER);
        let x = tree.add_arg(tp, "x", ArgParser::Double, false);
        let y = tree.add_arg(x, "y", ArgParser::Double, false);
        tree.add_arg(y, "z", ArgParser::Double, true);
        tree.add_arg(tp, "player", ArgParser::SingleWord, true);

        // /dimension <overworld|nether|end>
        let dim = tree.add_literal(0, "dimension", false, permission::GAMEMASTER);
        tree.add_arg(dim, "target", ArgParser::SingleWord, true);

        // /gamemode <mode>
        let gm = tree.add_literal(0, "gamemode", false, permission::GAMEMASTER);
        tree.add_arg(gm, "mode", ArgParser::SingleWord, true);

        // /time <query | set <value>>
        let time = tree.add_literal(0, "time", false, permission::GAMEMASTER);
        tree.add_literal(time, "query", true, permission::GAMEMASTER);
        let time_set = tree.add_literal(time, "set", false, permission::GAMEMASTER);
        tree.add_arg(time_set, "value", ArgParser::SingleWord, true);

        // /tick <query | rate <tps> | freeze | unfreeze | sprint <ticks|stop>>
        let tick = tree.add_literal(0, "tick", false, permission::GAMEMASTER);
        tree.add_literal(tick, "query", true, permission::GAMEMASTER);
        tree.add_literal(tick, "freeze", true, permission::GAMEMASTER);
        tree.add_literal(tick, "unfreeze", true, permission::GAMEMASTER);
        let tick_rate = tree.add_literal(tick, "rate", false, permission::GAMEMASTER);
        tree.add_arg(tick_rate, "rate", ArgParser::Double, true);
        let tick_sprint = tree.add_literal(tick, "sprint", false, permission::GAMEMASTER);
        tree.add_arg(tick_sprint, "ticks", ArgParser::SingleWord, true);

        // /setblock <x> <y> <z> <block>
        let sb = tree.add_literal(0, "setblock", false, permission::GAMEMASTER);
        let sb_x = tree.add_arg(sb, "x", ArgParser::Double, false);
        let sb_y = tree.add_arg(sb_x, "y", ArgParser::Double, false);
        let sb_z = tree.add_arg(sb_y, "z", ArgParser::Double, false);
        tree.add_arg(sb_z, "block", ArgParser::SingleWord, true);

        // /summon <mob>
        let summon = tree.add_literal(0, "summon", false, permission::GAMEMASTER);
        tree.add_arg(summon, "mob", ArgParser::SingleWord, true);

        // /op <player>, /deop <player>
        let op = tree.add_literal(0, "op", false, permission::ADMIN);
        tree.add_arg(op, "player", ArgParser::SingleWord, true);
        let deop = tree.add_literal(0, "deop", false, permission::ADMIN);
        tree.add_arg(deop, "player", ArgParser::SingleWord, true);

        // /save-all, /stop
        tree.add_literal(0, "save-all", true, permission::ADMIN);
        tree.add_literal(0, "stop", true, permission::ADMIN);

        tree
    }

    fn add_literal(&mut self, parent: usize, name: &str, executable: bool, min_perm: u8) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(CommandNode {
            kind: NodeKind::Literal {
                name: name.to_owned(),
                min_perm,
            },
            executable,
            children: Vec::new(),
        });
        self.nodes[parent].children.push(idx);
        idx
    }

    fn add_arg(&mut self, parent: usize, name: &str, parser: ArgParser, executable: bool) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(CommandNode {
            kind: NodeKind::Argument {
                name: name.to_owned(),
                parser,
            },
            executable,
            children: Vec::new(),
        });
        self.nodes[parent].children.push(idx);
        idx
    }

    /// Returns the required minimum permission level for a top-level command literal.
    pub fn required_permission(&self, cmd_name: &str) -> u8 {
        for &child_idx in &self.nodes[0].children {
            if let NodeKind::Literal { name, min_perm } = &self.nodes[child_idx].kind
                && name.eq_ignore_ascii_case(cmd_name)
            {
                return *min_perm;
            }
        }
        permission::ALL
    }

    /// Encodes the command tree into MC 26.3 `ClientboundCommandsPacket` (`id = 16`)
    /// filtered to commands accessible at `player_perm`.
    pub fn encode_commands_packet(&self, player_perm: u8) -> Vec<u8> {
        let mut w = PacketWriter::with_capacity(256);
        w.write_varint(self.nodes.len() as i32);

        for (idx, node) in self.nodes.iter().enumerate() {
            let mut flags: u8 = match node.kind {
                NodeKind::Root => 0x00,
                NodeKind::Literal { .. } => 0x01,
                NodeKind::Argument { .. } => 0x02,
            };
            if node.executable {
                flags |= 0x04;
            }
            w.write_u8(flags);

            // Filter top-level children by permission
            let children: Vec<usize> = if idx == 0 {
                node.children
                    .iter()
                    .copied()
                    .filter(|&c| match &self.nodes[c].kind {
                        NodeKind::Literal { min_perm, .. } => player_perm >= *min_perm,
                        _ => true,
                    })
                    .collect()
            } else {
                node.children.clone()
            };

            w.write_varint(children.len() as i32);
            for child in children {
                w.write_varint(child as i32);
            }

            match &node.kind {
                NodeKind::Root => {}
                NodeKind::Literal { name, .. } => {
                    w.write_string(name);
                }
                NodeKind::Argument { name, parser } => {
                    w.write_string(name);
                    match parser {
                        ArgParser::Double => {
                            w.write_varint(2); // brigadier:double
                            w.write_u8(0); // no min/max flags
                        }
                        ArgParser::SingleWord => {
                            w.write_varint(5); // brigadier:string
                            w.write_varint(0); // SINGLE_WORD
                        }
                    }
                }
            }
        }

        w.write_varint(0); // root index
        w.into_bytes().to_vec()
    }
}

/// Parses, checks permissions, and executes a slash command directly against `ServerLevel`.
pub async fn execute_command(level: &mut ServerLevel, entity_id: EntityId, raw_command: &str) {
    let trimmed = raw_command.trim().trim_start_matches('/');
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(&cmd) = parts.first() else {
        send_reply(level, entity_id, "Empty command.");
        return;
    };

    let cmd_lower = cmd.to_ascii_lowercase();
    let required = level.commands.required_permission(&cmd_lower);
    if level.player_permission(entity_id) < required {
        send_reply(
            level,
            entity_id,
            &format!("Insufficient permissions to run /{cmd_lower}."),
        );
        return;
    }

    match cmd_lower.as_str() {
        "tps" => {
            let snap = level.metrics.snapshot();
            send_reply(
                level,
                entity_id,
                &format!(
                    "TPS: {:.1}/{} | MSPT: {:.2}ms (avg {:.2}ms) | Ticks: {}",
                    snap.tps, TICKS_PER_SECOND, snap.last_mspt, snap.avg_mspt, snap.ticks
                ),
            );
        }
        "perf" => {
            let players = level
                .entities
                .query::<hecs::With<&EntityIdentity, &PlayerState>>()
                .iter()
                .count();
            let entities_total = level.entities.len();
            let entities_active = level.active_entity_count();
            let mut loaded_chunks = 0usize;
            let mut scheduled_ticks = 0usize;
            for dim in level.dimensions.values() {
                loaded_chunks += dim.chunks.loaded_chunk_count().await;
                scheduled_ticks += dim.runtime.scheduled_tick_count();
            }
            let report =
                level
                    .metrics
                    .format_perf_report(Some(crate::server::tick::LevelPerfStats {
                        players,
                        entities_total,
                        entities_active,
                        loaded_chunks,
                        scheduled_ticks,
                    }));
            send_reply(level, entity_id, &report);
        }
        "seed" => send_reply(
            level,
            entity_id,
            &format!("Seed: [{}]", level.level_data.seed),
        ),
        "tp" => handle_tp(level, entity_id, &parts[1..]).await,
        "dimension" => handle_dimension(level, entity_id, &parts[1..]).await,
        "gamemode" => handle_gamemode(level, entity_id, &parts[1..]),
        "time" => handle_time(level, entity_id, &parts[1..]),
        "tick" => handle_tick(level, entity_id, &parts[1..]),
        "summon" => handle_summon(level, entity_id, &parts[1..]),
        "setblock" => handle_setblock(level, entity_id, &parts[1..]).await,
        "op" => handle_op(level, entity_id, &parts[1..], true),
        "deop" => handle_op(level, entity_id, &parts[1..], false),
        "save-all" => {
            level.save_all_players();
            level.save_ops();
            level.save_level_data();
            match level.save_all_dimensions().await {
                Ok(saved) => send_reply(
                    level,
                    entity_id,
                    &format!(
                        "Saved {saved} dirty chunk(s), player data, ops.json, and level.dat to disk."
                    ),
                ),
                Err(e) => send_reply(level, entity_id, &format!("Save failed: {e}")),
            }
        }
        "stop" => {
            if let Ok(body) = encode_system_chat("Stopping the server...", false) {
                level.broadcast(OutboundPacket::new(ids::PLAY_CB_SYSTEM_CHAT, body));
            }
            level.request_shutdown();
        }
        other => send_reply(
            level,
            entity_id,
            &format!(
                "Unknown command: /{other}. Available: /tps, /perf, /seed, /tp, /dimension, /gamemode, /time, /tick, /summon, /setblock, /op, /deop, /save-all, /stop"
            ),
        ),
    }
}

fn send_reply(level: &ServerLevel, entity_id: EntityId, msg: &str) {
    if let Ok(body) = encode_system_chat(msg, false) {
        level.send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_SYSTEM_CHAT, body),
        );
    }
}

fn handle_op(level: &mut ServerLevel, entity_id: EntityId, args: &[&str], grant: bool) {
    let Some(&target_name) = args.first() else {
        let usage = if grant {
            "Usage: /op <player>"
        } else {
            "Usage: /deop <player>"
        };
        send_reply(level, entity_id, usage);
        return;
    };

    let changed = if grant {
        level.add_op(target_name)
    } else {
        level.remove_op(target_name)
    };

    if !changed {
        let msg = if grant {
            format!("{target_name} is already a server operator.")
        } else {
            format!("{target_name} is not a server operator.")
        };
        send_reply(level, entity_id, &msg);
        return;
    }

    level.sync_ops_across_dimensions();

    let target_lower = target_name.to_ascii_lowercase();
    let online_target = level
        .entities
        .query::<(&EntityIdentity, &PlayerState)>()
        .iter()
        .find(|(_, p)| p.name.to_ascii_lowercase() == target_lower)
        .map(|(ident, _)| ident.id);
    if let Some(target_id) = online_target {
        level.send_commands_packet(target_id);
        if target_id != entity_id {
            let notice = if grant {
                "You are now a server operator."
            } else {
                "You are no longer a server operator."
            };
            send_reply(level, target_id, notice);
        }
    }

    let reply = if grant {
        format!("Made {target_name} a server operator.")
    } else {
        format!("Made {target_name} no longer a server operator.")
    };
    send_reply(level, entity_id, &reply);
}

// Level.isInSpawnableBounds uses the floored block position and exclusive upper bounds.
fn valid_destination(x: f64, y: f64, z: f64) -> bool {
    (-30_000_000.0..30_000_000.0).contains(&x)
        && (-20_000_000.0..20_000_000.0).contains(&y)
        && (-30_000_000.0..30_000_000.0).contains(&z)
}

// Vec3Argument centers absolute integer X/Z. Explicit decimals (including .0)
// preserve the requested coordinate, and the vertical axis is never centered.
fn teleport_horizontal(raw: &str) -> Result<f64, std::num::ParseFloatError> {
    let value = raw.parse::<f64>()?;
    Ok(if raw.parse::<i64>().is_ok() {
        value + 0.5
    } else {
        value
    })
}

async fn handle_tp(level: &mut ServerLevel, entity_id: EntityId, args: &[&str]) {
    // Support `/tp <dimension>` and `/tp <dimension> <x> <y> <z>`
    if let Some(&first) = args.first()
        && let Some(target_dim) = normalize_dimension_id(first)
    {
        let dest_pos = if args.len() == 1 {
            None
        } else if args.len() == 4 {
            let (Ok(x), Ok(y), Ok(z)) = (
                teleport_horizontal(args[1]),
                args[2].parse::<f64>(),
                teleport_horizontal(args[3]),
            ) else {
                send_reply(
                    level,
                    entity_id,
                    "Invalid coordinates. Usage: /tp <dimension> <x> <y> <z>",
                );
                return;
            };
            if !valid_destination(x, y, z) {
                send_reply(level, entity_id, "Invalid teleport destination.");
                return;
            }
            Some(Vec3::new(x, y, z))
        } else {
            send_reply(level, entity_id, "Usage: /tp <dimension> [<x> <y> <z>]");
            return;
        };

        if level
            .transfer_player_dimension(entity_id, target_dim, dest_pos)
            .await
        {
            let pos = level.entities.position(entity_id).unwrap_or(Vec3::ZERO);
            send_reply(
                level,
                entity_id,
                &format!(
                    "Teleported to {target_dim} ({:.1}, {:.1}, {:.1})",
                    pos.x, pos.y, pos.z
                ),
            );
        } else {
            send_reply(
                level,
                entity_id,
                &format!("Dimension {target_dim} is not available."),
            );
        }
        return;
    }

    if args.len() == 1 {
        teleport_to_player(level, entity_id, args[0]).await;
        return;
    }

    if args.len() != 3 {
        send_reply(
            level,
            entity_id,
            "Usage: /tp <x> <y> <z> | /tp <dimension> [<x> <y> <z>] | /tp <player>",
        );
        return;
    }
    let (Ok(x), Ok(y), Ok(z)) = (
        teleport_horizontal(args[0]),
        args[1].parse::<f64>(),
        teleport_horizontal(args[2]),
    ) else {
        send_reply(
            level,
            entity_id,
            "Invalid coordinates. Usage: /tp <x> <y> <z>",
        );
        return;
    };

    if !valid_destination(x, y, z) {
        send_reply(level, entity_id, "Invalid teleport destination.");
        return;
    }
    let new_pos = Vec3::new(x, y, z);
    if teleport_entity_to(level, entity_id, new_pos) {
        send_reply(
            level,
            entity_id,
            &format!("Teleported to ({x:.1}, {y:.1}, {z:.1})"),
        );
    }
}

fn teleport_entity_to(level: &mut ServerLevel, entity_id: EntityId, new_pos: Vec3) -> bool {
    let Some(tf) = level.entity_transform(entity_id) else {
        return false;
    };
    level.cancel_player_actions(entity_id);
    level.dismount_vehicle(entity_id);
    level.set_entity_velocity(entity_id, Vec3::ZERO);
    level.with_living_mut(entity_id, |living| living.fall_distance = 0.);
    // TeleportCommand marks non-gliding targets grounded until their next move.
    let grounded = level
        .with_player(entity_id, |p| !p.fall_flying)
        .unwrap_or(false);
    level.handle_player_move(entity_id, new_pos, None, None, grounded);
    level.send_player_position(entity_id, new_pos, tf.yaw, tf.pitch);
    true
}

async fn teleport_to_player(level: &mut ServerLevel, entity_id: EntityId, target_name: &str) {
    let target_lower = target_name.to_ascii_lowercase();
    let found = level
        .entities
        .query::<(&EntityIdentity, &PlayerState, &Transform)>()
        .iter()
        .find(|(_, p, _)| p.name.to_ascii_lowercase() == target_lower)
        .map(|(ident, p, tf)| (ident.dimension.clone(), p.name.clone(), tf.position));

    if let Some((target_dim, resolved_name, pos)) = found {
        let current_dim = level.entity_dimension(entity_id).to_owned();
        let moved = if target_dim == current_dim {
            teleport_entity_to(level, entity_id, pos)
        } else {
            level
                .transfer_player_dimension(entity_id, &target_dim, Some(pos))
                .await
        };
        if moved {
            send_reply(level, entity_id, &format!("Teleported to {resolved_name}"));
        } else {
            send_reply(
                level,
                entity_id,
                &format!("Could not teleport to {resolved_name}."),
            );
        }
        return;
    }

    if let Some(coord_tx) = &level.coordinator_tx {
        let _ = coord_tx.send(super::level::CoordinatorEvent::TeleportToPlayer {
            requester_id: entity_id,
            target_name: target_name.to_owned(),
        });
        return;
    }
    send_reply(
        level,
        entity_id,
        &format!("No player named '{target_name}' is online."),
    );
}

async fn handle_dimension(level: &mut ServerLevel, entity_id: EntityId, args: &[&str]) {
    let Some(&dim_arg) = args.first() else {
        let cur = level.entity_dimension(entity_id).to_owned();
        send_reply(
            level,
            entity_id,
            &format!("Current dimension: {cur}. Usage: /dimension <overworld|nether|end>"),
        );
        return;
    };
    let Some(target_dim) = normalize_dimension_id(dim_arg) else {
        send_reply(
            level,
            entity_id,
            &format!("Unknown dimension '{dim_arg}'. Valid: overworld, nether, end"),
        );
        return;
    };
    if level
        .transfer_player_dimension(entity_id, target_dim, None)
        .await
    {
        send_reply(level, entity_id, &format!("Switched to {target_dim}"));
    } else {
        send_reply(
            level,
            entity_id,
            &format!("Dimension {target_dim} is not available."),
        );
    }
}

/// Player ability bitmask for a game mode.
pub fn abilities_flags(mode: GameMode) -> u8 {
    match mode {
        GameMode::Creative => 0x01 | 0x04 | 0x08,
        GameMode::Spectator => 0x01 | 0x02 | 0x04,
        GameMode::Survival | GameMode::Adventure => 0,
    }
}

pub(super) fn ability_packet(
    mode: GameMode,
    flying: bool,
    speeds: crate::entity::AbilitySpeeds,
) -> Vec<u8> {
    let flags = abilities_flags(mode)
        | if mode == GameMode::Creative && flying {
            2
        } else {
            0
        };
    crate::protocol::packets::encode_player_abilities(flags, speeds.fly, speeds.walk)
}

fn handle_gamemode(level: &mut ServerLevel, entity_id: EntityId, args: &[&str]) {
    let Some(&mode_str) = args.first() else {
        send_reply(
            level,
            entity_id,
            "Usage: /gamemode <survival|creative|adventure|spectator>",
        );
        return;
    };

    let mode = match mode_str.to_ascii_lowercase().as_str() {
        "survival" | "s" | "0" => GameMode::Survival,
        "creative" | "c" | "1" => GameMode::Creative,
        "adventure" | "a" | "2" => GameMode::Adventure,
        "spectator" | "sp" | "3" => GameMode::Spectator,
        _ => {
            send_reply(level, entity_id, &format!("Unknown gamemode: {mode_str}"));
            return;
        }
    };

    if let Some((player, living)) = level
        .entities
        .query_one_mut::<(&mut PlayerState, Option<&mut LivingStats>)>(entity_id)
    {
        let changed = player.game_mode != mode;
        player.game_mode = mode;
        if changed && mode == GameMode::Creative {
            player.post_impulse_grace_ticks = 0;
        }
        player.flying = matches!(mode, GameMode::Spectator);
        if matches!(mode, GameMode::Survival | GameMode::Adventure)
            && let Some(living) = living
        {
            living.fall_distance = 0.0;
        }
        if changed {
            level.cancel_player_actions(entity_id);
        }
    }

    // GameEvent 3 = CHANGE_GAME_MODE
    level.send_to(
        entity_id,
        OutboundPacket::new(ids::PLAY_CB_GAME_EVENT, encode_game_event(3, mode.as_f32())),
    );
    if let Some(uuid) = level.entities.uuid(entity_id) {
        level.broadcast(OutboundPacket::new(
            ids::PLAY_CB_PLAYER_INFO_UPDATE,
            encode_player_info_gamemode(uuid, mode as u8),
        ));
    }
    level.sync_player_abilities(entity_id);
    send_reply(
        level,
        entity_id,
        &format!("Set own game mode to {} Mode", mode.display_name()),
    );
}

fn handle_time(level: &mut ServerLevel, entity_id: EntityId, args: &[&str]) {
    match args {
        ["query"] => {
            let day_time = level.day_time;
            send_reply(level, entity_id, &format!("The time is {day_time}"));
        }
        ["set", val] => {
            let ticks = match val.to_ascii_lowercase().as_str() {
                "day" => 1000,
                "noon" => 6000,
                "night" => 13000,
                "midnight" => 18000,
                other => match other.parse::<i64>() {
                    Ok(t) if t >= 0 => t,
                    _ => {
                        send_reply(
                            level,
                            entity_id,
                            "Usage: /time set <day|noon|night|midnight|ticks>",
                        );
                        return;
                    }
                },
            };
            level.day_time = ticks;
            let game_time = level.metrics.ticks() as i64;
            let pkt = OutboundPacket::new(
                ids::PLAY_CB_SET_TIME,
                encode_set_time(game_time, ticks, 1.0),
            );
            level.broadcast(pkt);
            send_reply(level, entity_id, &format!("Set the time to {ticks}"));
        }
        _ => send_reply(
            level,
            entity_id,
            "Usage: /time <query | set <day|noon|night|midnight|ticks>>",
        ),
    }
}

fn handle_tick(level: &mut ServerLevel, entity_id: EntityId, args: &[&str]) {
    match args {
        ["query"] => {
            let rate = level.tick_rate.tick_rate();
            let frozen = level.tick_rate.is_frozen();
            let sprint = level.tick_rate.sprint_ticks_remaining();
            send_reply(
                level,
                entity_id,
                &format!("Tick rate: {rate:.1} TPS | frozen={frozen} | sprint_remaining={sprint}"),
            );
        }
        ["rate", val] => match val.parse::<f32>() {
            Ok(rate) if rate.is_finite() => {
                let effective = level.tick_rate.set_tick_rate(rate);
                send_reply(
                    level,
                    entity_id,
                    &format!("Set target tick rate to {effective:.1} TPS"),
                );
            }
            _ => send_reply(level, entity_id, "Usage: /tick rate <tps>"),
        },
        ["freeze"] => {
            level.tick_rate.set_frozen(true);
            level.broadcast_time_sync();
            send_reply(level, entity_id, "Game is frozen.");
        }
        ["unfreeze"] => {
            level.tick_rate.set_frozen(false);
            level.broadcast_time_sync();
            send_reply(level, entity_id, "Game is running normally.");
        }
        ["sprint", "stop"] => {
            let cancelled = level.tick_rate.stop_sprint();
            send_reply(
                level,
                entity_id,
                &format!("Stopped sprinting ({cancelled} ticks remaining)."),
            );
        }
        ["sprint", val] => match val.parse::<u64>() {
            Ok(ticks) if ticks > 0 => {
                level.tick_rate.start_sprint(ticks);
                send_reply(level, entity_id, &format!("Sprinting for {ticks} ticks."));
            }
            _ => send_reply(level, entity_id, "Usage: /tick sprint <ticks|stop>"),
        },
        _ => send_reply(
            level,
            entity_id,
            "Usage: /tick <query | rate <tps> | freeze | unfreeze | sprint <ticks|stop>>",
        ),
    }
}

async fn handle_setblock(level: &mut ServerLevel, entity_id: EntityId, args: &[&str]) {
    if args.len() != 4 {
        send_reply(level, entity_id, "Usage: /setblock <x> <y> <z> <block>");
        return;
    }
    let (Ok(x), Ok(y), Ok(z)) = (
        args[0].parse::<i32>(),
        args[1].parse::<i32>(),
        args[2].parse::<i32>(),
    ) else {
        send_reply(
            level,
            entity_id,
            "Invalid coordinates. Usage: /setblock <x> <y> <z> <block>",
        );
        return;
    };
    let Some(state_id) = GameRegistries::global().block_state_id(args[3]) else {
        send_reply(
            level,
            entity_id,
            &format!(
                "Unknown block '{}'. Usage: /setblock <x> <y> <z> <block>",
                args[3]
            ),
        );
        return;
    };
    let dim = level.entity_dimension(entity_id).to_owned();
    let pos = BlockPos::new(x, y, z);
    level.set_world_block_in(&dim, pos, state_id).await;
    send_reply(
        level,
        entity_id,
        &format!("Set block {} at ({x}, {y}, {z})", args[3]),
    );
}

fn handle_summon(level: &mut ServerLevel, entity_id: EntityId, args: &[&str]) {
    let Some(&mob_str) = args.first() else {
        send_reply(level, entity_id, "Usage: /summon <pig|cow|sheep|zombie>");
        return;
    };
    let Some(mob_kind) = MobKind::from_name(mob_str) else {
        send_reply(
            level,
            entity_id,
            &format!("Unknown mob: {mob_str}. Supported: pig, cow, sheep, zombie"),
        );
        return;
    };
    let Some((dim, pos)) = level
        .entities
        .query_one::<(&EntityIdentity, &Transform)>(entity_id)
        .get()
        .ok()
        .map(|(ident, tf)| (ident.dimension.clone(), tf.position))
    else {
        return;
    };
    match level.spawn_mob_in(&dim, mob_kind, pos) {
        Some(mob_id) => send_reply(
            level,
            entity_id,
            &format!("Summoned {} (id={mob_id})", mob_kind.entity_type_name()),
        ),
        None => send_reply(level, entity_id, "Chunk is full (entity cap reached)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::PacketReader;

    #[test]
    fn horizontal_teleport_coordinates_center_only_integer_literals() {
        for (raw, expected) in [("0", 0.5), ("-2", -1.5), ("-2.0", -2.), ("4.25", 4.25)] {
            assert_eq!(teleport_horizontal(raw).unwrap(), expected);
        }
    }

    #[test]
    fn command_tree_encodes_and_filters_by_permission() {
        let tree = CommandTree::build_default();
        assert_eq!(tree.required_permission("tps"), permission::ALL);
        assert_eq!(tree.required_permission("perf"), permission::ALL);
        assert_eq!(tree.required_permission("seed"), permission::GAMEMASTER);
        assert_eq!(tree.required_permission("tp"), permission::GAMEMASTER);
        assert_eq!(tree.required_permission("tick"), permission::GAMEMASTER);
        assert_eq!(tree.required_permission("setblock"), permission::GAMEMASTER);
        assert_eq!(tree.required_permission("op"), permission::ADMIN);
        assert_eq!(tree.required_permission("deop"), permission::ADMIN);
        assert_eq!(tree.required_permission("stop"), permission::ADMIN);

        let admin_bytes = tree.encode_commands_packet(permission::ADMIN);
        let mut r = PacketReader::new(&admin_bytes);
        let node_count = r.read_varint().unwrap();
        assert!(node_count >= 15);
        // Root node flags = 0x00, children count = 14 for admin
        assert_eq!(r.read_u8().unwrap(), 0x00);
        assert_eq!(r.read_varint().unwrap(), 14);

        let player_bytes = tree.encode_commands_packet(permission::ALL);
        let mut r2 = PacketReader::new(&player_bytes);
        let _node_count = r2.read_varint().unwrap();
        assert_eq!(r2.read_u8().unwrap(), 0x00);
        // /tps and /perf are visible to permission::ALL
        assert_eq!(r2.read_varint().unwrap(), 2);
    }

    #[tokio::test]
    async fn seed_command_reports_world_seed_and_respects_permissions() {
        use std::sync::{Arc, atomic::AtomicI32};
        use tokio::sync::watch;
        use uuid::Uuid;

        use crate::protocol::packets::decode_system_chat;
        use crate::server::{LevelAction, TickMetrics, outbound_channel};
        use crate::world::{ChunkManager, LevelData, SuperflatGenerator};

        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let (shutdown, _) = watch::channel(false);
        let (mut level, handle) = ServerLevel::new(
            chunks,
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(10)),
            shutdown,
        );
        level.apply_level_data(
            LevelData {
                seed: -424_242_424_242,
                ..Default::default()
            },
            None,
        );
        level.enforce_op = true;

        let (tx, mut rx) = outbound_channel();
        handle.send(LevelAction::PlayerJoin {
            entity_id: 1,
            uuid: Uuid::from_u128(1),
            name: "PlayerOne".to_owned(),
            properties: Vec::new(),
            view_distance: 2,
            tx,
        });
        level.tick().await;
        while rx.try_recv().is_ok() {}

        execute_command(&mut level, 1, "/seed").await;
        let denied = rx.try_recv().expect("permission reply");
        assert_eq!(denied.id, ids::PLAY_CB_SYSTEM_CHAT);
        assert_eq!(
            decode_system_chat(&denied.body).unwrap(),
            ("Insufficient permissions to run /seed.".to_owned(), false)
        );

        level.add_op("PlayerOne".to_owned());
        execute_command(&mut level, 1, "/seed").await;
        let reply = rx.try_recv().expect("seed reply");
        assert_eq!(reply.id, ids::PLAY_CB_SYSTEM_CHAT);
        assert_eq!(
            decode_system_chat(&reply.body).unwrap(),
            ("Seed: [-424242424242]".to_owned(), false)
        );
    }

    #[tokio::test]
    async fn tp_command_teleports_to_named_player() {
        use std::sync::{Arc, atomic::AtomicI32};
        use tokio::sync::watch;
        use uuid::Uuid;

        use crate::core::Vec3;
        use crate::protocol::packets::decode_system_chat;
        use crate::server::{LevelAction, TickMetrics, outbound_channel};
        use crate::world::{ChunkManager, SuperflatGenerator};

        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let (shutdown, _) = watch::channel(false);
        let (mut level, handle) = ServerLevel::new(
            chunks,
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(10)),
            shutdown,
        );
        level.enforce_op = true;
        level.add_op("Alice".to_owned());

        let (alice_tx, mut alice_rx) = outbound_channel();
        let (bob_tx, mut bob_rx) = outbound_channel();
        handle.send(LevelAction::PlayerJoin {
            entity_id: 1,
            uuid: Uuid::from_u128(1),
            name: "Alice".to_owned(),
            properties: Vec::new(),
            view_distance: 2,
            tx: alice_tx,
        });
        handle.send(LevelAction::PlayerJoin {
            entity_id: 2,
            uuid: Uuid::from_u128(2),
            name: "Bob".to_owned(),
            properties: Vec::new(),
            view_distance: 2,
            tx: bob_tx,
        });
        level.tick().await;
        while alice_rx.try_recv().is_ok() {}
        while bob_rx.try_recv().is_ok() {}

        let destination = Vec3::new(12.0, 70.0, 34.0);
        level.handle_player_move(2, destination, None, None, true);
        execute_command(&mut level, 1, "/tp bob").await;

        let reply = loop {
            let pkt = alice_rx.try_recv().expect("tp reply");
            if pkt.id == ids::PLAY_CB_SYSTEM_CHAT {
                break pkt;
            }
        };
        assert_eq!(
            decode_system_chat(&reply.body).unwrap(),
            ("Teleported to Bob".to_owned(), false)
        );
        let pos = level.entities.position(1).expect("Alice position");
        assert!((pos.x - destination.x).abs() < 1e-6);
        assert!((pos.y - destination.y).abs() < 1e-6);
        assert!((pos.z - destination.z).abs() < 1e-6);

        execute_command(&mut level, 1, "/tp Nobody").await;
        let reply = loop {
            let pkt = alice_rx.try_recv().expect("not found reply");
            if pkt.id == ids::PLAY_CB_SYSTEM_CHAT {
                break pkt;
            }
        };
        assert_eq!(
            decode_system_chat(&reply.body).unwrap(),
            ("No player named 'Nobody' is online.".to_owned(), false)
        );
    }
}
