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

use crate::core::{ChunkPos, Identifier, MC_VERSION, PROTOCOL_VERSION, Vec3};
use crate::protocol::packets::{
    ClientIntent, ClientIntentionPacket, ClientboundHelloPacket, ClientboundLoginFinishedPacket,
    ClientboundPlayLoginPacket, ClientboundPlayerPositionPacket, KnownPack, ProfileProperty,
    ServerStatusPayload, ServerboundHelloPacket, ServerboundKeyPacket, ServerboundMovePlayerPos,
    ServerboundMovePlayerPosRot, StatusDescription, StatusPlayers, StatusVersion,
    decode_keep_alive, decode_ping_request, encode_brand_payload, encode_chunk_batch_finished,
    encode_forget_level_chunk, encode_game_event, encode_keep_alive, encode_login_compression,
    encode_login_disconnect, encode_pong_response, encode_select_known_packs,
    encode_set_chunk_cache_center, encode_status_response, ids,
};
use crate::protocol::{
    PacketFramer, ProtocolError, Result, ServerKeypair, generate_verify_token,
    minecraft_server_hash, offline_player_uuid,
};
use crate::world::{ChunkManager, SuperflatGenerator, chunk_view_diff};

use super::auth::MojangAuthClient;
use super::config::ServerConfig;

/// Shared server state visible to active client connections.
pub struct SharedServerState {
    pub config: ServerConfig,
    pub keypair: ServerKeypair,
    pub auth_client: MojangAuthClient,
    pub chunks: Arc<ChunkManager>,
    pub online_players: AtomicU32,
    pub next_entity_id: AtomicI32,
}

impl SharedServerState {
    pub fn new(config: ServerConfig) -> Result<Self> {
        let keypair = ServerKeypair::generate()?;
        let auth_client = MojangAuthClient::new(&config.session_server_url);
        let generator = Arc::new(SuperflatGenerator::default());
        let chunks = match &config.region_dir {
            Some(dir) => ChunkManager::with_region_dir(dir.clone(), generator)
                .map_err(|e| ProtocolError::Io(std::io::Error::other(e.to_string())))?,
            None => ChunkManager::in_memory(generator),
        };
        Ok(Self {
            config,
            keypair,
            auth_client,
            chunks: Arc::new(chunks),
            online_players: AtomicU32::new(0),
            next_entity_id: AtomicI32::new(1),
        })
    }
}

struct AuthenticatedPlayer {
    uuid: Uuid,
    name: String,
    properties: Vec<ProfileProperty>,
}

enum HandshakeOutcome {
    Status,
    Login,
    Disconnected,
}

/// Handles a single TCP client connection through its full lifecycle.
pub async fn handle_connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    shared: Arc<SharedServerState>,
    shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let _ = stream.set_nodelay(true);
    let mut framer = PacketFramer::new();

    let res = match handle_handshake(&mut stream, &mut framer, peer).await? {
        HandshakeOutcome::Status => handle_status(&mut stream, &mut framer, &shared).await,
        HandshakeOutcome::Disconnected => Ok(()),
        HandshakeOutcome::Login => {
            match handle_login(&mut stream, &mut framer, peer, &shared).await {
                Ok(Some(player)) => {
                    handle_configuration(&mut stream, &mut framer, peer).await?;
                    handle_play(&mut stream, &mut framer, peer, &shared, &player, shutdown).await
                }
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            }
        }
    };

    match res {
        Ok(()) | Err(ProtocolError::ConnectionClosed) => Ok(()),
        Err(e) => {
            warn!(%peer, error = %e, "connection terminated with error");
            Err(e)
        }
    }
}

async fn handle_handshake(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    peer: SocketAddr,
) -> Result<HandshakeOutcome> {
    let (pkt_id, body) = framer.read_packet(stream).await?;
    if pkt_id != ids::HS_SB_INTENTION {
        return Err(ProtocolError::UnexpectedPacketId {
            state: "handshake",
            id: pkt_id,
        });
    }
    let intention = ClientIntentionPacket::decode(&body)?;
    debug!(%peer, protocol = intention.protocol_version, intent = ?intention.intent, "handshake");

    match intention.intent {
        ClientIntent::Status => Ok(HandshakeOutcome::Status),
        ClientIntent::Login | ClientIntent::Transfer => {
            if intention.protocol_version != PROTOCOL_VERSION {
                let msg = format!(
                    r#"{{"text":"Unsupported protocol {} (server expects {} / MC {})"}}"#,
                    intention.protocol_version, PROTOCOL_VERSION, MC_VERSION
                );
                framer
                    .write_packet(
                        stream,
                        ids::LOGIN_CB_DISCONNECT,
                        &encode_login_disconnect(&msg),
                    )
                    .await?;
                return Ok(HandshakeOutcome::Disconnected);
            }
            Ok(HandshakeOutcome::Login)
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

async fn handle_login(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    peer: SocketAddr,
    shared: &SharedServerState,
) -> Result<Option<AuthenticatedPlayer>> {
    let (pkt_id, body) = framer.read_packet(stream).await?;
    if pkt_id != ids::LOGIN_SB_HELLO {
        return Err(ProtocolError::UnexpectedPacketId {
            state: "login",
            id: pkt_id,
        });
    }
    let hello = ServerboundHelloPacket::decode(&body)?;

    let player = if shared.config.online_mode {
        match authenticate_online_mode(stream, framer, peer, shared, &hello.name).await? {
            Some(p) => p,
            None => return Ok(None),
        }
    } else {
        AuthenticatedPlayer {
            uuid: offline_player_uuid(&hello.name),
            name: hello.name,
            properties: Vec::new(),
        }
    };

    if let Some(threshold) = shared.config.compression_threshold {
        framer
            .write_packet(
                stream,
                ids::LOGIN_CB_COMPRESSION,
                &encode_login_compression(threshold as i32),
            )
            .await?;
        framer.set_compression(Some(threshold));
    }

    let finished = ClientboundLoginFinishedPacket {
        uuid: player.uuid,
        name: player.name.clone(),
        properties: player.properties.clone(),
        session_id: Uuid::new_v4(),
    };
    framer
        .write_packet(stream, ids::LOGIN_CB_FINISHED, &finished.encode())
        .await?;

    let (ack_id, _) = framer.read_packet(stream).await?;
    if ack_id != ids::LOGIN_SB_ACKNOWLEDGED {
        return Err(ProtocolError::UnexpectedPacketId {
            state: "login_ack",
            id: ack_id,
        });
    }

    Ok(Some(player))
}

async fn authenticate_online_mode(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    peer: SocketAddr,
    shared: &SharedServerState,
    requested_name: &str,
) -> Result<Option<AuthenticatedPlayer>> {
    let challenge = generate_verify_token();
    let enc_req = ClientboundHelloPacket {
        server_id: String::new(),
        public_key: shared.keypair.public_key_der().to_vec(),
        challenge: challenge.to_vec(),
        should_authenticate: true,
    };
    framer
        .write_packet(stream, ids::LOGIN_CB_HELLO, &enc_req.encode())
        .await?;

    let (key_id, key_body) = framer.read_packet(stream).await?;
    if key_id != ids::LOGIN_SB_KEY {
        return Err(ProtocolError::UnexpectedPacketId {
            state: "login_key",
            id: key_id,
        });
    }
    let key_pkt = ServerboundKeyPacket::decode(&key_body)?;

    let dec_challenge = shared
        .keypair
        .decrypt_pkcs1v15(&key_pkt.encrypted_challenge)?;
    if dec_challenge.as_slice() != challenge {
        return Err(ProtocolError::InvalidVerifyToken);
    }

    let dec_secret = shared.keypair.decrypt_pkcs1v15(&key_pkt.encrypted_secret)?;
    let shared_secret: [u8; 16] = dec_secret
        .try_into()
        .map_err(|v: Vec<u8>| ProtocolError::InvalidSharedSecretLength(v.len()))?;

    framer.enable_encryption(&shared_secret);

    let server_hash = minecraft_server_hash("", &shared_secret, shared.keypair.public_key_der());
    match shared
        .auth_client
        .verify_has_joined(requested_name, &server_hash)
        .await
    {
        Ok(verified) => {
            debug!(%peer, player = %verified.name, uuid = %verified.uuid, "Mojang session verified");
            Ok(Some(AuthenticatedPlayer {
                uuid: verified.uuid,
                name: verified.name,
                properties: verified.properties,
            }))
        }
        Err(e) => {
            warn!(%peer, player = %requested_name, error = %e, "Mojang authentication failed");
            framer
                .write_packet(
                    stream,
                    ids::LOGIN_CB_DISCONNECT,
                    &encode_login_disconnect(r#"{"text":"Failed to verify username!"}"#),
                )
                .await?;
            Ok(None)
        }
    }
}

async fn handle_configuration(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    peer: SocketAddr,
) -> Result<()> {
    let brand = encode_brand_payload("ZCraft")?;
    framer
        .write_packet(stream, ids::CONFIG_CB_CUSTOM_PAYLOAD, &brand)
        .await?;

    let known_packs = [KnownPack {
        namespace: "minecraft".to_owned(),
        id: "core".to_owned(),
        version: MC_VERSION.to_owned(),
    }];
    framer
        .write_packet(
            stream,
            ids::CONFIG_CB_SELECT_KNOWN_PACKS,
            &encode_select_known_packs(&known_packs),
        )
        .await?;

    loop {
        let (cfg_id, _) = framer.read_packet(stream).await?;
        match cfg_id {
            ids::CONFIG_SB_CLIENT_INFO
            | ids::CONFIG_SB_CUSTOM_PAYLOAD
            | ids::CONFIG_SB_KEEP_ALIVE => {}
            ids::CONFIG_SB_SELECT_KNOWN_PACKS => {
                framer
                    .write_packet(stream, ids::CONFIG_CB_FINISH, &[])
                    .await?;
            }
            ids::CONFIG_SB_FINISH => return Ok(()),
            other => {
                debug!(%peer, packet_id = other, "ignoring optional configuration packet");
            }
        }
    }
}

async fn handle_play(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    peer: SocketAddr,
    shared: &SharedServerState,
    player: &AuthenticatedPlayer,
    shutdown: watch::Receiver<bool>,
) -> Result<()> {
    shared.online_players.fetch_add(1, Ordering::Relaxed);
    let entity_id = shared.next_entity_id.fetch_add(1, Ordering::Relaxed);
    info!(%peer, player = %player.name, uuid = %player.uuid, entity_id, "player joined play state");

    let play_res = async {
        let spawn_chunk = ChunkPos::ZERO;
        send_initial_play_state(stream, framer, shared, entity_id, spawn_chunk).await?;
        run_play_loop(stream, framer, peer, shared, spawn_chunk, shutdown).await
    }
    .await;

    shared.online_players.fetch_sub(1, Ordering::Relaxed);
    info!(%peer, player = %player.name, "player disconnected");
    play_res
}

async fn send_initial_play_state(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    shared: &SharedServerState,
    entity_id: i32,
    spawn_chunk: ChunkPos,
) -> Result<()> {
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
        .write_packet(stream, ids::PLAY_CB_LOGIN, &play_login.encode())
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
        .write_packet(stream, ids::PLAY_CB_PLAYER_POSITION, &spawn.encode())
        .await?;

    // GameEvent 13 = LEVEL_CHUNKS_LOAD_START
    framer
        .write_packet(stream, ids::PLAY_CB_GAME_EVENT, &encode_game_event(13, 0.0))
        .await?;

    let radius = shared.config.view_distance.clamp(0, 16);
    stream_chunk_view_update(stream, framer, &shared.chunks, None, spawn_chunk, radius).await
}

async fn stream_chunk_view_update(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    chunks: &ChunkManager,
    old_center: Option<ChunkPos>,
    new_center: ChunkPos,
    radius: i32,
) -> Result<()> {
    framer
        .write_packet(
            stream,
            ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
            &encode_set_chunk_cache_center(new_center.x, new_center.z),
        )
        .await?;

    let (to_load, to_unload) = chunk_view_diff(old_center, new_center, radius);

    for pos in to_unload {
        framer
            .write_packet(
                stream,
                ids::PLAY_CB_FORGET_LEVEL_CHUNK,
                &encode_forget_level_chunk(pos),
            )
            .await?;
    }

    if !to_load.is_empty() {
        framer
            .write_packet(stream, ids::PLAY_CB_CHUNK_BATCH_START, &[])
            .await?;
        let mut sent_chunks = 0;
        for pos in to_load {
            let handle = chunks
                .get_or_load_chunk(pos)
                .await
                .map_err(|e| ProtocolError::Io(std::io::Error::other(e.to_string())))?;
            let chunk_body = handle.read().await.encode_chunk_with_light_packet();
            framer
                .write_packet(stream, ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, &chunk_body)
                .await?;
            sent_chunks += 1;
        }
        framer
            .write_packet(
                stream,
                ids::PLAY_CB_CHUNK_BATCH_FINISHED,
                &encode_chunk_batch_finished(sent_chunks),
            )
            .await?;
    }

    Ok(())
}

async fn run_play_loop(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    peer: SocketAddr,
    shared: &SharedServerState,
    mut current_chunk: ChunkPos,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let radius = shared.config.view_distance.clamp(0, 16);
    let mut keepalive_timer = interval(Duration::from_secs(15));
    keepalive_timer.tick().await; // consume immediate first tick

    loop {
        tokio::select! {
            pkt = framer.read_packet(stream) => {
                let (pkt_id, body) = pkt?;
                match pkt_id {
                    ids::PLAY_SB_KEEP_ALIVE => {
                        let _id = decode_keep_alive(&body)?;
                    }
                    ids::PLAY_SB_MOVE_PLAYER_POS => {
                        let mv = ServerboundMovePlayerPos::decode(&body)?;
                        let next_chunk = mv.position.block_pos().chunk_pos();
                        if next_chunk != current_chunk {
                            stream_chunk_view_update(
                                stream,
                                framer,
                                &shared.chunks,
                                Some(current_chunk),
                                next_chunk,
                                radius,
                            )
                            .await?;
                            current_chunk = next_chunk;
                        }
                    }
                    ids::PLAY_SB_MOVE_PLAYER_POS_ROT => {
                        let mv = ServerboundMovePlayerPosRot::decode(&body)?;
                        let next_chunk = mv.position.block_pos().chunk_pos();
                        if next_chunk != current_chunk {
                            stream_chunk_view_update(
                                stream,
                                framer,
                                &shared.chunks,
                                Some(current_chunk),
                                next_chunk,
                                radius,
                            )
                            .await?;
                            current_chunk = next_chunk;
                        }
                    }
                    ids::PLAY_SB_ACCEPT_TELEPORTATION
                    | ids::PLAY_SB_CHUNK_BATCH_RECEIVED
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
                    .write_packet(stream, ids::PLAY_CB_KEEP_ALIVE, &encode_keep_alive(ts))
                    .await?;
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return Ok(());
                }
            }
        }
    }
}
