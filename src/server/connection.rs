//! Per-connection async protocol state machine (`Handshake -> Status | Login -> Configuration -> Play`).

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::time::interval;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::core::{BlockPos, ChunkPos, Identifier, MC_VERSION, PROTOCOL_VERSION, Vec3};
use crate::protocol::packets::{
    ClientIntent, ClientIntentionPacket, ClientboundHelloPacket, ClientboundLoginFinishedPacket,
    ClientboundPlayLoginPacket, ClientboundPlayerPositionPacket, KnownPack, ProfileProperty,
    ServerStatusPayload, ServerboundHelloPacket, ServerboundKeyPacket, ServerboundMovePlayerPos,
    ServerboundMovePlayerPosRot, ServerboundPlayerAction, ServerboundUseItemOn, StatusDescription,
    StatusPlayers, StatusVersion, decode_chat_command, decode_chat_message, decode_keep_alive,
    decode_ping_request, decode_set_carried_item, encode_block_changed_ack, encode_brand_payload,
    encode_chunk_batch_finished, encode_forget_level_chunk, encode_game_event, encode_keep_alive,
    encode_login_compression, encode_login_disconnect, encode_pong_response,
    encode_select_known_packs, encode_set_chunk_cache_center, encode_status_response,
    encode_system_chat, ids,
};
use crate::protocol::{
    PacketFramer, ProtocolError, Result, ServerKeypair, generate_verify_token,
    minecraft_server_hash, offline_player_uuid,
};
use crate::world::{ChunkManager, SuperflatGenerator, chunk_view_diff};

use super::auth::MojangAuthClient;
use super::command::{CommandOutcome, execute_command};
use super::config::ServerConfig;
use super::players::{OutboundPacket, PlayerRegistry};
use super::tick::TickMetrics;

const SPAWN_POS: Vec3 = Vec3::new(0.5, -48.0, 0.5);

/// Shared server state visible to active client connections.
pub struct SharedServerState {
    pub config: ServerConfig,
    pub keypair: ServerKeypair,
    pub auth_client: MojangAuthClient,
    pub chunks: Arc<ChunkManager>,
    pub players: PlayerRegistry,
    pub metrics: Arc<TickMetrics>,
    pub day_time: AtomicI64,
    pub online_players: AtomicU32,
    pub next_entity_id: AtomicI32,
    pub next_teleport_id: AtomicI32,
    shutdown_tx: watch::Sender<bool>,
}

impl SharedServerState {
    pub fn new(
        config: ServerConfig,
        metrics: Arc<TickMetrics>,
        shutdown_tx: watch::Sender<bool>,
    ) -> Result<Self> {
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
            players: PlayerRegistry::new(),
            metrics,
            day_time: AtomicI64::new(1000),
            online_players: AtomicU32::new(0),
            next_entity_id: AtomicI32::new(1),
            next_teleport_id: AtomicI32::new(2),
            shutdown_tx,
        })
    }

    pub fn request_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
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

    let (out_tx, out_rx) = mpsc::unbounded_channel::<OutboundPacket>();
    let play_res = async {
        let spawn_chunk = SPAWN_POS.block_pos().chunk_pos();
        send_initial_play_state(stream, framer, shared, entity_id, spawn_chunk).await?;

        let initial_multiplayer = shared
            .players
            .join(
                entity_id,
                player.uuid,
                player.name.clone(),
                player.properties.clone(),
                SPAWN_POS,
                out_tx,
            )
            .await;
        for pkt in initial_multiplayer {
            framer.write_packet(stream, pkt.id, &pkt.body).await?;
        }

        run_play_loop(
            stream,
            framer,
            peer,
            shared,
            entity_id,
            &player.name,
            spawn_chunk,
            out_rx,
            shutdown,
        )
        .await
    }
    .await;

    shared.players.leave(entity_id).await;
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

#[allow(clippy::too_many_arguments)]
async fn run_play_loop(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    peer: SocketAddr,
    shared: &SharedServerState,
    entity_id: i32,
    player_name: &str,
    mut current_chunk: ChunkPos,
    mut out_rx: mpsc::UnboundedReceiver<OutboundPacket>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let radius = shared.config.view_distance.clamp(0, 16);
    let mut keepalive_timer = interval(Duration::from_secs(15));
    keepalive_timer.tick().await; // consume immediate first tick

    loop {
        tokio::select! {
            pkt = framer.read_packet(stream) => {
                let (pkt_id, body) = pkt?;
                handle_play_packet(
                    stream,
                    framer,
                    peer,
                    shared,
                    entity_id,
                    player_name,
                    &mut current_chunk,
                    radius,
                    pkt_id,
                    &body,
                )
                .await?;
            }
            Some(out_pkt) = out_rx.recv() => {
                framer.write_packet(stream, out_pkt.id, &out_pkt.body).await?;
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

#[allow(clippy::too_many_arguments)]
async fn handle_play_packet(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    peer: SocketAddr,
    shared: &SharedServerState,
    entity_id: i32,
    player_name: &str,
    current_chunk: &mut ChunkPos,
    radius: i32,
    pkt_id: i32,
    body: &[u8],
) -> Result<()> {
    match pkt_id {
        ids::PLAY_SB_KEEP_ALIVE => {
            let _id = decode_keep_alive(body)?;
        }
        ids::PLAY_SB_CHAT => {
            let msg = decode_chat_message(body)?;
            let formatted = format!("<{player_name}> {msg}");
            let pkt = OutboundPacket::new(
                ids::PLAY_CB_SYSTEM_CHAT,
                encode_system_chat(&formatted, false)?,
            );
            shared.players.broadcast_packet(pkt).await;
        }
        ids::PLAY_SB_CHAT_COMMAND | ids::PLAY_SB_CHAT_COMMAND_SIGNED => {
            let raw_cmd = decode_chat_command(body)?;
            handle_command(
                stream,
                framer,
                shared,
                entity_id,
                current_chunk,
                radius,
                &raw_cmd,
            )
            .await?;
        }
        ids::PLAY_SB_MOVE_PLAYER_POS => {
            let mv = ServerboundMovePlayerPos::decode(body)?;
            handle_player_move(
                stream,
                framer,
                shared,
                entity_id,
                current_chunk,
                radius,
                mv.position,
                None,
                None,
                (mv.flags & 1) != 0,
            )
            .await?;
        }
        ids::PLAY_SB_MOVE_PLAYER_POS_ROT => {
            let mv = ServerboundMovePlayerPosRot::decode(body)?;
            handle_player_move(
                stream,
                framer,
                shared,
                entity_id,
                current_chunk,
                radius,
                mv.position,
                Some(mv.yaw),
                Some(mv.pitch),
                (mv.flags & 1) != 0,
            )
            .await?;
        }
        ids::PLAY_SB_PLAYER_ACTION => {
            let action = ServerboundPlayerAction::decode(body)?;
            handle_player_action(stream, framer, shared, action).await?;
        }
        ids::PLAY_SB_USE_ITEM_ON => {
            let use_item = ServerboundUseItemOn::decode(body)?;
            handle_use_item_on(stream, framer, shared, entity_id, use_item).await?;
        }
        ids::PLAY_SB_SET_CARRIED_ITEM => {
            let slot = decode_set_carried_item(body)?;
            shared.players.set_selected_slot(entity_id, slot).await;
        }
        ids::PLAY_SB_ACCEPT_TELEPORTATION
        | ids::PLAY_SB_CHUNK_BATCH_RECEIVED
        | ids::PLAY_SB_MOVE_PLAYER_ROT
        | ids::PLAY_SB_SET_CREATIVE_MODE_SLOT => {}
        other => {
            debug!(%peer, packet_id = other, "play packet received");
        }
    }
    Ok(())
}

async fn handle_command(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    shared: &SharedServerState,
    entity_id: i32,
    current_chunk: &mut ChunkPos,
    radius: i32,
    raw_cmd: &str,
) -> Result<()> {
    match execute_command(shared, entity_id, raw_cmd).await? {
        CommandOutcome::Reply(reply) => {
            let body = encode_system_chat(&reply, false)?;
            framer
                .write_packet(stream, ids::PLAY_CB_SYSTEM_CHAT, &body)
                .await?;
        }
        CommandOutcome::Teleported { reply, new_pos } => {
            let body = encode_system_chat(&reply, false)?;
            framer
                .write_packet(stream, ids::PLAY_CB_SYSTEM_CHAT, &body)
                .await?;
            let next_chunk = new_pos.block_pos().chunk_pos();
            if next_chunk != *current_chunk {
                stream_chunk_view_update(
                    stream,
                    framer,
                    &shared.chunks,
                    Some(*current_chunk),
                    next_chunk,
                    radius,
                )
                .await?;
                *current_chunk = next_chunk;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_player_move(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    shared: &SharedServerState,
    entity_id: i32,
    current_chunk: &mut ChunkPos,
    radius: i32,
    position: Vec3,
    yaw: Option<f32>,
    pitch: Option<f32>,
    on_ground: bool,
) -> Result<()> {
    shared
        .players
        .update_movement(entity_id, position, yaw, pitch, on_ground)
        .await;

    let next_chunk = position.block_pos().chunk_pos();
    if next_chunk != *current_chunk {
        stream_chunk_view_update(
            stream,
            framer,
            &shared.chunks,
            Some(*current_chunk),
            next_chunk,
            radius,
        )
        .await?;
        *current_chunk = next_chunk;
    }
    Ok(())
}

async fn handle_player_action(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    shared: &SharedServerState,
    action: ServerboundPlayerAction,
) -> Result<()> {
    if matches!(
        action.action,
        ServerboundPlayerAction::START_DESTROY_BLOCK | ServerboundPlayerAction::STOP_DESTROY_BLOCK
    ) {
        set_world_block(shared, action.pos, 0).await?;
    }
    framer
        .write_packet(
            stream,
            ids::PLAY_CB_BLOCK_CHANGED_ACK,
            &encode_block_changed_ack(action.sequence),
        )
        .await
}

async fn handle_use_item_on(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    shared: &SharedServerState,
    entity_id: i32,
    use_item: ServerboundUseItemOn,
) -> Result<()> {
    let target = use_item.pos.relative(use_item.direction);
    let block_state_id = shared.players.held_block_state(entity_id).await;
    set_world_block(shared, target, block_state_id).await?;
    framer
        .write_packet(
            stream,
            ids::PLAY_CB_BLOCK_CHANGED_ACK,
            &encode_block_changed_ack(use_item.sequence),
        )
        .await
}

async fn set_world_block(
    shared: &SharedServerState,
    pos: BlockPos,
    block_state_id: u32,
) -> Result<()> {
    let handle = shared
        .chunks
        .get_or_load_chunk(pos.chunk_pos())
        .await
        .map_err(|e| ProtocolError::Io(std::io::Error::other(e.to_string())))?;
    let (lx, _, lz) = pos.section_local();
    if handle
        .write()
        .await
        .set_block(usize::from(lx), pos.y, usize::from(lz), block_state_id)
        .is_some()
    {
        shared
            .players
            .broadcast_block_update(pos, block_state_id)
            .await;
    }
    Ok(())
}
