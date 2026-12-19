//! Built-in server command dispatcher (`/tps`, `/tp`, `/gamemode`, `/time`, `/save-all`, `/stop`).

use std::sync::atomic::Ordering;

use crate::core::{TICKS_PER_SECOND, Vec3};
use crate::protocol::Result;
use crate::protocol::packets::{
    ClientboundPlayerPositionPacket, encode_game_event, encode_set_time, encode_system_chat, ids,
};

use super::connection::SharedServerState;
use super::players::OutboundPacket;

/// Outcome of executing a player command.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandOutcome {
    /// Reply text sent back to the invoking player.
    Reply(String),
    /// Teleported the invoking player to `new_pos` (caller should update chunk view).
    Teleported { reply: String, new_pos: Vec3 },
}

/// Parses and executes a slash command (input without leading `/`).
pub async fn execute_command(
    shared: &SharedServerState,
    entity_id: i32,
    raw_command: &str,
) -> Result<CommandOutcome> {
    let trimmed = raw_command.trim().trim_start_matches('/');
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(&cmd) = parts.first() else {
        return Ok(CommandOutcome::Reply("Empty command.".to_owned()));
    };

    match cmd.to_ascii_lowercase().as_str() {
        "tps" => {
            let ticks = shared.metrics.ticks();
            let mspt = shared.metrics.last_mspt();
            Ok(CommandOutcome::Reply(format!(
                "TPS: {TICKS_PER_SECOND}.0 | MSPT: {mspt:.2}ms | Ticks: {ticks}"
            )))
        }
        "tp" => handle_tp(shared, entity_id, &parts[1..]).await,
        "gamemode" => handle_gamemode(shared, entity_id, &parts[1..]).await,
        "time" => handle_time(shared, &parts[1..]).await,
        "save-all" => match shared.chunks.save_dirty_chunks().await {
            Ok(saved) => Ok(CommandOutcome::Reply(format!(
                "Saved {saved} dirty chunk(s) to disk."
            ))),
            Err(e) => Ok(CommandOutcome::Reply(format!("Save failed: {e}"))),
        },
        "stop" => {
            let msg = encode_system_chat("Stopping the server...", false)?;
            shared
                .players
                .broadcast_packet(OutboundPacket::new(ids::PLAY_CB_SYSTEM_CHAT, msg))
                .await;
            shared.request_shutdown();
            Ok(CommandOutcome::Reply("Server stop requested.".to_owned()))
        }
        other => Ok(CommandOutcome::Reply(format!(
            "Unknown command: /{other}. Available: /tps, /tp, /gamemode, /time, /save-all, /stop"
        ))),
    }
}

async fn handle_tp(
    shared: &SharedServerState,
    entity_id: i32,
    args: &[&str],
) -> Result<CommandOutcome> {
    if args.len() != 3 {
        return Ok(CommandOutcome::Reply("Usage: /tp <x> <y> <z>".to_owned()));
    }
    let (Ok(x), Ok(y), Ok(z)) = (
        args[0].parse::<f64>(),
        args[1].parse::<f64>(),
        args[2].parse::<f64>(),
    ) else {
        return Ok(CommandOutcome::Reply(
            "Invalid coordinates. Usage: /tp <x> <y> <z>".to_owned(),
        ));
    };

    let new_pos = Vec3::new(x, y, z);
    let tp_id = shared.next_teleport_id.fetch_add(1, Ordering::Relaxed);
    let pkt = ClientboundPlayerPositionPacket {
        teleport_id: tp_id,
        position: new_pos,
        delta_movement: Vec3::ZERO,
        yaw: 0.0,
        pitch: 0.0,
        relative_flags: 0,
    };
    shared
        .players
        .send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_PLAYER_POSITION, pkt.encode()),
        )
        .await;
    shared
        .players
        .update_movement(entity_id, new_pos, None, None, false)
        .await;

    Ok(CommandOutcome::Teleported {
        reply: format!("Teleported to ({x:.1}, {y:.1}, {z:.1})"),
        new_pos,
    })
}

async fn handle_gamemode(
    shared: &SharedServerState,
    entity_id: i32,
    args: &[&str],
) -> Result<CommandOutcome> {
    let Some(&mode_str) = args.first() else {
        return Ok(CommandOutcome::Reply(
            "Usage: /gamemode <survival|creative|adventure|spectator>".to_owned(),
        ));
    };

    let (mode_id, mode_name) = match mode_str.to_ascii_lowercase().as_str() {
        "survival" | "s" | "0" => (0.0f32, "Survival"),
        "creative" | "c" | "1" => (1.0f32, "Creative"),
        "adventure" | "a" | "2" => (2.0f32, "Adventure"),
        "spectator" | "sp" | "3" => (3.0f32, "Spectator"),
        _ => {
            return Ok(CommandOutcome::Reply(format!(
                "Unknown gamemode: {mode_str}"
            )));
        }
    };

    // GameEvent 3 = CHANGE_GAME_MODE
    shared
        .players
        .send_to(
            entity_id,
            OutboundPacket::new(ids::PLAY_CB_GAME_EVENT, encode_game_event(3, mode_id)),
        )
        .await;

    Ok(CommandOutcome::Reply(format!(
        "Set own game mode to {mode_name} Mode"
    )))
}

async fn handle_time(shared: &SharedServerState, args: &[&str]) -> Result<CommandOutcome> {
    match args {
        ["query"] => {
            let day_time = shared.day_time.load(Ordering::Relaxed);
            Ok(CommandOutcome::Reply(format!("The time is {day_time}")))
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
                        return Ok(CommandOutcome::Reply(
                            "Usage: /time set <day|noon|night|midnight|ticks>".to_owned(),
                        ));
                    }
                },
            };
            shared.day_time.store(ticks, Ordering::Relaxed);
            let game_time = shared.metrics.ticks() as i64;
            let pkt = OutboundPacket::new(
                ids::PLAY_CB_SET_TIME,
                encode_set_time(game_time, ticks, 1.0),
            );
            shared.players.broadcast_packet(pkt).await;
            Ok(CommandOutcome::Reply(format!("Set the time to {ticks}")))
        }
        _ => Ok(CommandOutcome::Reply(
            "Usage: /time <query | set <day|noon|night|midnight|ticks>>".to_owned(),
        )),
    }
}
