//! Built-in server command dispatcher (`/tps`, `/tp`, `/gamemode`, `/time`, `/save-all`, `/stop`).
//!
//! Runs lock-free inside `ServerLevel`'s 20 TPS tick loop.

use crate::core::{TICKS_PER_SECOND, Vec3};
use crate::entity::{EntityId, GameMode};
use crate::protocol::packets::{
    ClientboundPlayerPositionPacket, encode_game_event, encode_set_time, encode_system_chat, ids,
};

use super::level::{OutboundPacket, ServerLevel};

/// Parses and executes a slash command directly against `ServerLevel`.
pub async fn execute_command(level: &mut ServerLevel, entity_id: EntityId, raw_command: &str) {
    let trimmed = raw_command.trim().trim_start_matches('/');
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(&cmd) = parts.first() else {
        send_reply(level, entity_id, "Empty command.");
        return;
    };

    match cmd.to_ascii_lowercase().as_str() {
        "tps" => {
            let ticks = level.metrics.ticks();
            let mspt = level.metrics.last_mspt();
            send_reply(
                level,
                entity_id,
                &format!("TPS: {TICKS_PER_SECOND}.0 | MSPT: {mspt:.2}ms | Ticks: {ticks}"),
            );
        }
        "tp" => handle_tp(level, entity_id, &parts[1..]),
        "gamemode" => handle_gamemode(level, entity_id, &parts[1..]),
        "time" => handle_time(level, entity_id, &parts[1..]),
        "save-all" => match level.chunks.save_dirty_chunks().await {
            Ok(saved) => send_reply(
                level,
                entity_id,
                &format!("Saved {saved} dirty chunk(s) to disk."),
            ),
            Err(e) => send_reply(level, entity_id, &format!("Save failed: {e}")),
        },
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
                "Unknown command: /{other}. Available: /tps, /tp, /gamemode, /time, /save-all, /stop"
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

fn handle_tp(level: &mut ServerLevel, entity_id: EntityId, args: &[&str]) {
    if args.len() != 3 {
        send_reply(level, entity_id, "Usage: /tp <x> <y> <z>");
        return;
    }
    let (Ok(x), Ok(y), Ok(z)) = (
        args[0].parse::<f64>(),
        args[1].parse::<f64>(),
        args[2].parse::<f64>(),
    ) else {
        send_reply(
            level,
            entity_id,
            "Invalid coordinates. Usage: /tp <x> <y> <z>",
        );
        return;
    };

    let new_pos = Vec3::new(x, y, z);
    let tp_id = level.next_teleport_id();
    let pkt = ClientboundPlayerPositionPacket {
        teleport_id: tp_id,
        position: new_pos,
        delta_movement: Vec3::ZERO,
        yaw: 0.0,
        pitch: 0.0,
        relative_flags: 0,
    };
    level.send_to(
        entity_id,
        OutboundPacket::new(ids::PLAY_CB_PLAYER_POSITION, pkt.encode()),
    );
    level.handle_player_move(entity_id, new_pos, None, None, false);
    send_reply(
        level,
        entity_id,
        &format!("Teleported to ({x:.1}, {y:.1}, {z:.1})"),
    );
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

    if let Some(player) = level
        .entities
        .get_mut(&entity_id)
        .and_then(|e| e.player.as_mut())
    {
        player.game_mode = mode;
    }

    // GameEvent 3 = CHANGE_GAME_MODE
    level.send_to(
        entity_id,
        OutboundPacket::new(ids::PLAY_CB_GAME_EVENT, encode_game_event(3, mode.as_f32())),
    );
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
