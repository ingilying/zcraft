//! Per-connection async protocol state machine (`Handshake -> Status | Login -> Configuration -> Play`).

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::interval;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::core::{Identifier, MC_VERSION, PROTOCOL_VERSION, Vec3};
use crate::protocol::packets::{
    ClientIntent, ClientIntentionPacket, ClientboundLoginFinishedPacket,
    ClientboundPlayLoginPacket, ClientboundPlayerPositionPacket, KnownPack, ServerStatusPayload,
    ServerboundHelloPacket, StatusDescription, StatusPlayers, StatusVersion, decode_keep_alive,
    decode_ping_request, encode_brand_payload, encode_chunk_batch_finished,
    encode_flat_chunk_with_light, encode_game_event, encode_keep_alive, encode_login_compression,
    encode_login_disconnect, encode_pong_response, encode_select_known_packs,
    encode_set_chunk_cache_center, encode_status_response, ids,
};
use crate::protocol::{ConnectionState, PacketFramer, ProtocolError, Result, offline_player_uuid};

use super::config::ServerConfig;

/// Shared server state visible to active client connections.
pub struct SharedServerState {
    pub config: ServerConfig,
    pub online_players: AtomicU32,
    pub next_entity_id: AtomicI32,
}

impl SharedServerState {
    pub fn new(config: ServerConfig) -> Self {
        Self {
            config,
            online_players: AtomicU32::new(0),
            next_entity_id: AtomicI32::new(1),
        }
    }
}

/// Handles a single TCP client connection through its full lifecycle.
pub async fn handle_connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    shared: Arc<SharedServerState>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let _ = stream.set_nodelay(true);
    let mut framer = PacketFramer::new();
    let mut state = ConnectionState::Handshake;
    let mut player_name = String::new();
    let mut player_uuid = Uuid::nil();
    let mut in_play = false;

    let res = async {
        // 1. Handshake
        let (pkt_id, body) = framer.read_packet(&mut stream).await?;
        if pkt_id != ids::HS_SB_INTENTION {
            return Err(ProtocolError::UnexpectedPacketId {
                state: "handshake",
                id: pkt_id,
            });
        }
        let intention = ClientIntentionPacket::decode(&body)?;
        debug!(%peer, protocol = intention.protocol_version, intent = ?intention.intent, "handshake");

        match intention.intent {
            ClientIntent::Status => {
                state = ConnectionState::Status;
                handle_status(&mut stream, &mut framer, &shared).await?;
                return Ok(());
            }
            ClientIntent::Login | ClientIntent::Transfer => {
                if intention.protocol_version != PROTOCOL_VERSION {
                    let msg = format!(
                        r#"{{"text":"Unsupported protocol {} (server expects {} / MC {})"}}"#,
                        intention.protocol_version, PROTOCOL_VERSION, MC_VERSION
                    );
                    framer
                        .write_packet(&mut stream, ids::LOGIN_CB_DISCONNECT, &encode_login_disconnect(&msg))
                        .await?;
                    return Ok(());
                }
                state = ConnectionState::Login;
            }
        }

        // 2. Login
        if state == ConnectionState::Login {
            let (pkt_id, body) = framer.read_packet(&mut stream).await?;
            if pkt_id != ids::LOGIN_SB_HELLO {
                return Err(ProtocolError::UnexpectedPacketId {
                    state: "login",
                    id: pkt_id,
                });
            }
            let hello = ServerboundHelloPacket::decode(&body)?;
            player_name = hello.name;
            player_uuid = if shared.config.online_mode {
                hello.profile_id
            } else {
                offline_player_uuid(&player_name)
            };

            if let Some(threshold) = shared.config.compression_threshold {
                framer
                    .write_packet(
                        &mut stream,
                        ids::LOGIN_CB_COMPRESSION,
                        &encode_login_compression(threshold as i32),
                    )
                    .await?;
                framer.set_compression(Some(threshold));
            }

            let finished = ClientboundLoginFinishedPacket {
                uuid: player_uuid,
                name: player_name.clone(),
                session_id: Uuid::new_v4(),
            };
            framer
                .write_packet(&mut stream, ids::LOGIN_CB_FINISHED, &finished.encode())
                .await?;

            // Wait for ServerboundLoginAcknowledged
            let (ack_id, _) = framer.read_packet(&mut stream).await?;
            if ack_id != ids::LOGIN_SB_ACKNOWLEDGED {
                return Err(ProtocolError::UnexpectedPacketId {
                    state: "login_ack",
                    id: ack_id,
                });
            }
            state = ConnectionState::Configuration;
        }

        // 3. Configuration
        if state == ConnectionState::Configuration {
            let brand = encode_brand_payload("ZCraft")?;
            framer
                .write_packet(&mut stream, ids::CONFIG_CB_CUSTOM_PAYLOAD, &brand)
                .await?;

            let known_packs = [KnownPack {
                namespace: "minecraft".to_owned(),
                id: "core".to_owned(),
                version: MC_VERSION.to_owned(),
            }];
            framer
                .write_packet(
                    &mut stream,
                    ids::CONFIG_CB_SELECT_KNOWN_PACKS,
                    &encode_select_known_packs(&known_packs),
                )
                .await?;

            // Read client configuration packets until we receive SelectKnownPacks, then finish config.
            loop {
                let (cfg_id, _) = framer.read_packet(&mut stream).await?;
                match cfg_id {
                    ids::CONFIG_SB_CLIENT_INFO | ids::CONFIG_SB_CUSTOM_PAYLOAD | ids::CONFIG_SB_KEEP_ALIVE => {}
                    ids::CONFIG_SB_SELECT_KNOWN_PACKS => {
                        framer
                            .write_packet(&mut stream, ids::CONFIG_CB_FINISH, &[])
                            .await?;
                    }
                    ids::CONFIG_SB_FINISH => {
                        state = ConnectionState::Play;
                        break;
                    }
                    other => {
                        debug!(%peer, packet_id = other, "ignoring optional configuration packet");
                    }
                }
            }
        }

        // 4. Play (minimal superflat join loop)
        if state == ConnectionState::Play {
            shared.online_players.fetch_add(1, Ordering::Relaxed);
            in_play = true;
            let entity_id = shared.next_entity_id.fetch_add(1, Ordering::Relaxed);
            info!(%peer, player = %player_name, %player_uuid, entity_id, "player joined play state");

            let overworld = Identifier::parse("minecraft:overworld")?;
            let play_login = ClientboundPlayLoginPacket {
                player_id: entity_id,
                hardcore: false,
                dimensions: vec![overworld.clone()],
                max_players: shared.config.max_players as i32,
                view_distance: shared.config.view_distance,
                simulation_distance: shared.config.simulation_distance,
                reduced_debug_info: false,
                show_death_screen: true,
                do_limited_crafting: false,
                dimension_type_id: 0,
                dimension: overworld,
                hashed_seed: 0,
                game_type: 1, // Creative
                previous_game_type: -1,
                is_debug: false,
                is_flat: true,
                portal_cooldown: 0,
                sea_level: 63,
                online_mode: shared.config.online_mode,
                enforces_secure_chat: false,
            };
            framer
                .write_packet(&mut stream, ids::PLAY_CB_LOGIN, &play_login.encode())
                .await?;

            let spawn = ClientboundPlayerPositionPacket {
                teleport_id: 1,
                position: Vec3::new(0.5, -48.0, 0.5),
                delta_movement: Vec3::ZERO,
                yaw: 0.0,
                pitch: 0.0,
                relative_flags: 0,
            };
            framer
                .write_packet(&mut stream, ids::PLAY_CB_PLAYER_POSITION, &spawn.encode())
                .await?;

            // GameEvent 13 = LEVEL_CHUNKS_LOAD_START
            framer
                .write_packet(&mut stream, ids::PLAY_CB_GAME_EVENT, &encode_game_event(13, 0.0))
                .await?;

            framer
                .write_packet(
                    &mut stream,
                    ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
                    &encode_set_chunk_cache_center(0, 0),
                )
                .await?;

            // Send initial flat chunk batch around (0, 0)
            let radius = shared.config.view_distance.clamp(0, 4);
            framer
                .write_packet(&mut stream, ids::PLAY_CB_CHUNK_BATCH_START, &[])
                .await?;
            let mut sent_chunks = 0;
            for cx in -radius..=radius {
                for cz in -radius..=radius {
                    let chunk_body = encode_flat_chunk_with_light(cx, cz, 24, 1);
                    framer
                        .write_packet(&mut stream, ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, &chunk_body)
                        .await?;
                    sent_chunks += 1;
                }
            }
            framer
                .write_packet(
                    &mut stream,
                    ids::PLAY_CB_CHUNK_BATCH_FINISHED,
                    &encode_chunk_batch_finished(sent_chunks),
                )
                .await?;

            let mut keepalive_timer = interval(Duration::from_secs(15));
            keepalive_timer.tick().await; // consume immediate first tick

            loop {
                tokio::select! {
                    pkt = framer.read_packet(&mut stream) => {
                        let (pkt_id, body) = pkt?;
                        match pkt_id {
                            ids::PLAY_SB_KEEP_ALIVE => {
                                let _id = decode_keep_alive(&body)?;
                            }
                            ids::PLAY_SB_ACCEPT_TELEPORTATION
                            | ids::PLAY_SB_CHUNK_BATCH_RECEIVED
                            | ids::PLAY_SB_MOVE_PLAYER_POS
                            | ids::PLAY_SB_MOVE_PLAYER_POS_ROT
                            | ids::PLAY_SB_MOVE_PLAYER_ROT => {}
                            other => {
                                debug!(%peer, packet_id = other, "play packet received");
                            }
                        }
                    }
                    _ = keepalive_timer.tick() => {
                        let ts = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis() as i64;
                        framer
                            .write_packet(&mut stream, ids::PLAY_CB_KEEP_ALIVE, &encode_keep_alive(ts))
                            .await?;
                    }
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                }
            }
        }

        Ok(())
    }
    .await;

    if in_play {
        shared.online_players.fetch_sub(1, Ordering::Relaxed);
        info!(%peer, player = %player_name, "player disconnected");
    }

    match res {
        Ok(()) | Err(ProtocolError::ConnectionClosed) => Ok(()),
        Err(e) => {
            warn!(%peer, error = %e, "connection terminated with error");
            Err(e)
        }
    }
}

async fn handle_status(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    shared: &SharedServerState,
) -> Result<()> {
    for _ in 0..2 {
        let (pkt_id, body) = match framer.read_packet(stream).await {
            Ok(v) => v,
            Err(ProtocolError::ConnectionClosed) => return Ok(()),
            Err(e) => return Err(e),
        };
        match pkt_id {
            ids::STATUS_SB_REQUEST => {
                let payload = ServerStatusPayload {
                    version: StatusVersion {
                        name: MC_VERSION.to_owned(),
                        protocol: PROTOCOL_VERSION,
                    },
                    players: StatusPlayers {
                        max: shared.config.max_players,
                        online: shared.online_players.load(Ordering::Relaxed),
                    },
                    description: StatusDescription {
                        text: shared.config.motd.clone(),
                    },
                    enforces_secure_chat: false,
                };
                framer
                    .write_packet(
                        stream,
                        ids::STATUS_CB_RESPONSE,
                        &encode_status_response(&payload)?,
                    )
                    .await?;
            }
            ids::STATUS_SB_PING => {
                let ts = decode_ping_request(&body)?;
                framer
                    .write_packet(stream, ids::STATUS_CB_PONG, &encode_pong_response(ts))
                    .await?;
                return Ok(());
            }
            other => {
                return Err(ProtocolError::UnexpectedPacketId {
                    state: "status",
                    id: other,
                });
            }
        }
    }
    Ok(())
}
