//! Per-connection async protocol state machine (`Handshake -> Status | Login -> Configuration -> Play`).
//!
//! During `Play`, this module performs pure async TCP framing/decoding and forwards
//! all gameplay inputs to `ServerLevel` via `LevelHandle`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::interval;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::core::{
    ChunkPos, Identifier, MC_VERSION, PROTOCOL_VERSION, RuntimeSynchronizedData, Vec3,
};
use crate::protocol::packets::{
    ClientInformation, ClientIntent, ClientIntentionPacket, ClientboundHelloPacket,
    ClientboundLoginFinishedPacket, ClientboundPlayLoginPacket, ClientboundPlayerPositionPacket,
    KnownPack, ProfileProperty, ServerStatusPayload, ServerboundContainerButtonClick,
    ServerboundContainerClick, ServerboundHelloPacket, ServerboundInteract, ServerboundKeyPacket,
    ServerboundMovePlayerPos, ServerboundMovePlayerPosRot, ServerboundMovePlayerRot,
    ServerboundMovePlayerStatusOnly, ServerboundPlaceRecipe, ServerboundPlayerAction,
    ServerboundPlayerCommand, ServerboundPlayerInput, ServerboundSetCreativeModeSlot,
    ServerboundSignUpdate, ServerboundUseItem, ServerboundUseItemOn, StatusDescription,
    StatusPlayers, StatusVersion, decode_accept_teleportation, decode_attack, decode_chat_command,
    decode_chat_message, decode_client_command, decode_client_information, decode_container_close,
    decode_keep_alive, decode_move_vehicle, decode_paddle_boat, decode_ping_request,
    decode_player_abilities, decode_punch, decode_rename_item, decode_select_known_packs,
    decode_select_trade, decode_set_beacon, decode_set_carried_item, encode_brand_payload,
    encode_chunk_batch_finished, encode_disconnect, encode_game_event, encode_keep_alive,
    encode_login_compression, encode_login_disconnect, encode_pong_response, encode_registry_data,
    encode_select_known_packs, encode_set_chunk_cache_center, encode_set_default_spawn_position,
    encode_status_response, encode_update_enabled_features, encode_update_tags, ids,
    obfuscate_seed,
};
use crate::protocol::{
    PacketFramer, PacketReader, ProtocolError, Result, ServerKeypair, generate_verify_token,
    minecraft_server_hash, offline_player_uuid,
};
use crate::world::{ChunkManager, DIM_OVERWORLD, chunk_view_diff};

use super::auth::MojangAuthClient;
use super::config::ServerConfig;
use super::level::{
    LevelAction, LevelHandle, OutboundReceiver, SPAWN_POS, outbound_channel,
    peek_saved_player_join_state,
};

/// Shared server state visible to active client connections.
pub struct SharedServerState {
    pub config: ServerConfig,
    pub keypair: ServerKeypair,
    pub auth_client: MojangAuthClient,
    pub chunks: Arc<ChunkManager>,
    pub dimension_chunks: HashMap<String, Arc<ChunkManager>>,
    pub dimension_sea_levels: HashMap<String, i32>,
    pub overworld_spawn: Vec3,
    pub world_seed: i64,
    pub player_data_dir: Option<PathBuf>,
    pub level: LevelHandle,
    pub synchronized_data: Arc<RuntimeSynchronizedData>,
    pub sea_level: i32,
    pub online_players: AtomicU32,
    pub next_entity_id: Arc<AtomicI32>,
    shutdown_tx: watch::Sender<bool>,
}

impl SharedServerState {
    pub fn new(
        config: ServerConfig,
        chunks: Arc<ChunkManager>,
        level: LevelHandle,
        synchronized_data: Arc<RuntimeSynchronizedData>,
        sea_level: i32,
        next_entity_id: Arc<AtomicI32>,
        shutdown_tx: watch::Sender<bool>,
    ) -> Result<Self> {
        let keypair = ServerKeypair::generate()?;
        let auth_client = MojangAuthClient::new(&config.session_server_url);
        let world_seed = config.seed.unwrap_or(0);
        let mut dimension_chunks = HashMap::new();
        dimension_chunks.insert(DIM_OVERWORLD.to_owned(), Arc::clone(&chunks));
        let mut dimension_sea_levels = HashMap::new();
        dimension_sea_levels.insert(DIM_OVERWORLD.to_owned(), sea_level);
        Ok(Self {
            config,
            keypair,
            auth_client,
            chunks,
            dimension_chunks,
            dimension_sea_levels,
            overworld_spawn: SPAWN_POS,
            world_seed,
            player_data_dir: None,
            level,
            synchronized_data,
            sea_level,
            online_players: AtomicU32::new(0),
            next_entity_id,
            shutdown_tx,
        })
    }

    pub fn with_world_seed(mut self, seed: i64) -> Self {
        self.world_seed = seed;
        self
    }

    pub fn with_overworld_spawn(mut self, spawn: Vec3) -> Self {
        self.overworld_spawn = spawn;
        self
    }

    pub fn with_player_data_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.player_data_dir = dir;
        self
    }

    pub fn with_dimension_chunks(
        mut self,
        dim_id: &str,
        chunks: Arc<ChunkManager>,
        sea_level: i32,
    ) -> Self {
        self.dimension_chunks.insert(dim_id.to_owned(), chunks);
        self.dimension_sea_levels
            .insert(dim_id.to_owned(), sea_level);
        self
    }

    pub fn chunks_for_dimension(&self, dim_id: &str) -> Arc<ChunkManager> {
        self.dimension_chunks
            .get(dim_id)
            .cloned()
            .unwrap_or_else(|| Arc::clone(&self.chunks))
    }

    pub fn sea_level_for_dimension(&self, dim_id: &str) -> i32 {
        self.dimension_sea_levels
            .get(dim_id)
            .copied()
            .unwrap_or(self.sea_level)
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
                    match handle_configuration(&mut stream, &mut framer, peer, &shared).await {
                        Ok(client_info) => {
                            handle_play(
                                stream,
                                framer,
                                peer,
                                &shared,
                                &player,
                                client_info,
                                shutdown,
                            )
                            .await
                        }
                        Err(e) => {
                            if !matches!(e, ProtocolError::ConnectionClosed | ProtocolError::Io(_))
                                && let Ok(body) =
                                    encode_disconnect(&format!("Configuration error: {e}"))
                            {
                                let _ = write_with_timeout(framer.write_packet(
                                    &mut stream,
                                    ids::CONFIG_CB_DISCONNECT,
                                    &body,
                                ))
                                .await;
                            }
                            Err(e)
                        }
                    }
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
                write_with_timeout(framer.write_packet(
                    stream,
                    ids::LOGIN_CB_DISCONNECT,
                    &encode_login_disconnect(&msg),
                ))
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
                write_with_timeout(framer.write_packet(
                    stream,
                    ids::STATUS_CB_RESPONSE,
                    &encode_status_response(&payload)?,
                ))
                .await?;
            }
            ids::STATUS_SB_PING => {
                let ts = decode_ping_request(&body)?;
                write_with_timeout(framer.write_packet(
                    stream,
                    ids::STATUS_CB_PONG,
                    &encode_pong_response(ts),
                ))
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
        write_with_timeout(framer.write_packet(
            stream,
            ids::LOGIN_CB_COMPRESSION,
            &encode_login_compression(threshold as i32),
        ))
        .await?;
        framer.set_compression(Some(threshold));
    }

    let finished = ClientboundLoginFinishedPacket {
        uuid: player.uuid,
        name: player.name.clone(),
        properties: player.properties.clone(),
        session_id: Uuid::new_v4(),
    };
    write_with_timeout(framer.write_packet(stream, ids::LOGIN_CB_FINISHED, &finished.encode()))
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
    write_with_timeout(framer.write_packet(stream, ids::LOGIN_CB_HELLO, &enc_req.encode())).await?;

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
            write_with_timeout(framer.write_packet(
                stream,
                ids::LOGIN_CB_DISCONNECT,
                &encode_login_disconnect(r#"{"text":"Failed to verify username!"}"#),
            ))
            .await?;
            Ok(None)
        }
    }
}

fn registry_entries_for_client(
    synced: &crate::core::SynchronizedRegistry,
    known_pack_accepted: bool,
) -> Vec<(Identifier, Option<crate::nbt::NbtTag>)> {
    synced
        .entries
        .iter()
        .enumerate()
        .map(|(idx, id)| {
            let data = if known_pack_accepted {
                None
            } else {
                synced.entry_nbt.get(idx).cloned().flatten()
            };
            (id.clone(), data)
        })
        .collect()
}

async fn handle_configuration(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    peer: SocketAddr,
    shared: &SharedServerState,
) -> Result<ClientInformation> {
    let brand = encode_brand_payload("ZCraft")?;
    write_with_timeout(framer.write_packet(stream, ids::CONFIG_CB_CUSTOM_PAYLOAD, &brand)).await?;

    let vanilla_feature = [Identifier::parse("minecraft:vanilla")?];
    write_with_timeout(framer.write_packet(
        stream,
        ids::CONFIG_CB_UPDATE_ENABLED_FEATURES,
        &encode_update_enabled_features(&vanilla_feature),
    ))
    .await?;

    let known_packs = [KnownPack {
        namespace: "minecraft".to_owned(),
        id: "core".to_owned(),
        version: MC_VERSION.to_owned(),
    }];
    write_with_timeout(framer.write_packet(
        stream,
        ids::CONFIG_CB_SELECT_KNOWN_PACKS,
        &encode_select_known_packs(&known_packs),
    ))
    .await?;

    let mut client_info = ClientInformation::default();
    loop {
        let (cfg_id, cfg_body) = framer.read_packet(stream).await?;
        match cfg_id {
            ids::CONFIG_SB_CLIENT_INFO => {
                if let Ok(info) = decode_client_information(&cfg_body) {
                    client_info = info;
                }
            }
            ids::CONFIG_SB_CUSTOM_PAYLOAD | ids::CONFIG_SB_KEEP_ALIVE => {}
            ids::CONFIG_SB_SELECT_KNOWN_PACKS => {
                let selected = decode_select_known_packs(&cfg_body).unwrap_or_else(|e| {
                    warn!(%peer, error = %e, "invalid select_known_packs payload; sending full registry data");
                    Vec::new()
                });
                let known_pack_accepted = selected.iter().any(|pack| {
                    pack.namespace == "minecraft" && pack.id == "core" && pack.version == MC_VERSION
                });
                // Only omit element payloads when the client acknowledged the matching known
                // pack; otherwise send the retained datapack NBT so clients always receive
                // environment attributes such as `minecraft:audio/ambient_sounds`.
                for synced in &shared.synchronized_data.registries {
                    let entries = registry_entries_for_client(synced, known_pack_accepted);
                    let body = encode_registry_data(&synced.registry, &entries)?;
                    write_with_timeout(framer.write_packet(
                        stream,
                        ids::CONFIG_CB_REGISTRY_DATA,
                        &body,
                    ))
                    .await?;
                }
                write_with_timeout(framer.write_packet(
                    stream,
                    ids::CONFIG_CB_UPDATE_TAGS,
                    &encode_update_tags(&shared.synchronized_data.tags),
                ))
                .await?;
                write_with_timeout(framer.write_packet(stream, ids::CONFIG_CB_FINISH, &[])).await?;
            }
            ids::CONFIG_SB_FINISH => return Ok(client_info),
            other => {
                debug!(%peer, packet_id = other, "ignoring optional configuration packet");
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_play(
    mut stream: TcpStream,
    mut framer: PacketFramer,
    peer: SocketAddr,
    shared: &SharedServerState,
    player: &AuthenticatedPlayer,
    client_info: ClientInformation,
    shutdown: watch::Receiver<bool>,
) -> Result<()> {
    shared.online_players.fetch_add(1, Ordering::Relaxed);
    let entity_id = shared.next_entity_id.fetch_add(1, Ordering::Relaxed);
    info!(%peer, player = %player.name, uuid = %player.uuid, entity_id, "player joined play state");

    let (out_tx, out_rx) = outbound_channel();
    let play_res = async {
        let saved = shared
            .player_data_dir
            .as_deref()
            .and_then(|dir| peek_saved_player_join_state(dir, player.uuid));
        let (speeds, flying) = saved
            .as_ref()
            .map(|s| (s.ability_speeds, s.flying))
            .unwrap_or_default();
        let (join_dim, join_pos, join_yaw, join_pitch, join_mode) = match saved {
            Some(s) if shared.dimension_chunks.contains_key(&s.dimension) => {
                (s.dimension, s.position, s.yaw, s.pitch, s.game_mode)
            }
            Some(s) => (
                DIM_OVERWORLD.to_owned(),
                shared.overworld_spawn,
                0.0,
                0.0,
                s.game_mode,
            ),
            None => (
                DIM_OVERWORLD.to_owned(),
                shared.overworld_spawn,
                0.0,
                0.0,
                shared.config.default_game_mode,
            ),
        };
        let spawn_chunk = join_pos.block_pos().chunk_pos();
        let server_radius = shared.config.view_distance.clamp(0, 16);
        let radius = i32::from(client_info.view_distance)
            .clamp(0, 16)
            .min(server_radius);
        send_initial_play_state(
            &mut stream,
            &mut framer,
            shared,
            entity_id,
            &join_dim,
            join_pos,
            join_yaw,
            join_pitch,
            join_mode,
            super::command::ability_packet(join_mode, flying, speeds),
            spawn_chunk,
            radius,
        )
        .await?;

        if join_dim != DIM_OVERWORLD {
            shared.level.set_entity_route(entity_id, &join_dim);
        }
        // Queue initial client information before join so the join snapshot already
        // carries the player's skin layers and main hand.
        shared.level.send(LevelAction::PlayerClientInfo {
            entity_id,
            skin_parts: client_info.skin_parts,
            main_hand: client_info.main_hand,
            view_distance: None,
        });
        shared.level.send(LevelAction::PlayerJoin {
            entity_id,
            uuid: player.uuid,
            name: player.name.clone(),
            properties: player.properties.clone(),
            view_distance: radius,
            tx: out_tx,
        });
        shared
            .level
            .send(LevelAction::PlayerInitialPositionSent { entity_id });

        run_play_loop(
            stream,
            framer,
            peer,
            &shared.level,
            entity_id,
            server_radius,
            out_rx,
            shutdown,
        )
        .await
    }
    .await;

    shared.level.send(LevelAction::PlayerLeave { entity_id });
    shared.online_players.fetch_sub(1, Ordering::Relaxed);
    info!(%peer, player = %player.name, "player disconnected");
    play_res
}

#[allow(clippy::too_many_arguments)]
async fn send_initial_play_state(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    shared: &SharedServerState,
    entity_id: i32,
    join_dim: &str,
    join_pos: Vec3,
    join_yaw: f32,
    join_pitch: f32,
    join_mode: crate::entity::GameMode,
    abilities: Vec<u8>,
    spawn_chunk: ChunkPos,
    radius: i32,
) -> Result<()> {
    let overworld = Identifier::parse("minecraft:overworld")?;
    let nether = Identifier::parse("minecraft:the_nether")?;
    let the_end = Identifier::parse("minecraft:the_end")?;
    let join_dim_ident = Identifier::parse(join_dim)?;
    let play_login = ClientboundPlayLoginPacket {
        player_id: entity_id,
        hardcore: false,
        dimensions: vec![overworld.clone(), nether, the_end],
        max_players: shared.config.max_players as i32,
        view_distance: shared.config.view_distance,
        simulation_distance: shared.config.simulation_distance,
        reduced_debug_info: false,
        show_death_screen: true,
        do_limited_crafting: false,
        dimension_type_id: shared.synchronized_data.dimension_type_id(join_dim),
        dimension: join_dim_ident,
        hashed_seed: obfuscate_seed(shared.world_seed),
        game_type: join_mode as u8,
        previous_game_type: -1,
        is_debug: false,
        is_flat: join_dim == DIM_OVERWORLD
            && matches!(
                shared.config.generator,
                super::config::GeneratorKind::Superflat
            ),
        portal_cooldown: 0,
        sea_level: shared.sea_level_for_dimension(join_dim),
        online_mode: shared.config.online_mode,
        enforces_secure_chat: false,
    };
    write_with_timeout(framer.write_packet(stream, ids::PLAY_CB_LOGIN, &play_login.encode()))
        .await?;

    write_with_timeout(framer.write_packet(stream, ids::PLAY_CB_PLAYER_ABILITIES, &abilities))
        .await?;

    write_with_timeout(framer.write_packet(
        stream,
        ids::PLAY_CB_SET_DEFAULT_SPAWN_POSITION,
        &encode_set_default_spawn_position(
            &overworld,
            shared.overworld_spawn.block_pos(),
            0.0,
            0.0,
        ),
    ))
    .await?;

    let spawn = ClientboundPlayerPositionPacket {
        teleport_id: 1,
        position: join_pos,
        delta_movement: Vec3::ZERO,
        yaw: join_yaw,
        pitch: join_pitch,
        relative_flags: 0,
    };
    write_with_timeout(framer.write_packet(stream, ids::PLAY_CB_PLAYER_POSITION, &spawn.encode()))
        .await?;

    // GameEvent 13 = LEVEL_CHUNKS_LOAD_START
    write_with_timeout(framer.write_packet(
        stream,
        ids::PLAY_CB_GAME_EVENT,
        &encode_game_event(13, 0.0),
    ))
    .await?;

    write_with_timeout(framer.write_packet(
        stream,
        ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
        &encode_set_chunk_cache_center(spawn_chunk.x, spawn_chunk.z),
    ))
    .await?;

    let dim_chunks = shared.chunks_for_dimension(join_dim);
    let initial_radius = super::level::initial_login_chunk_radius(join_dim, radius);
    let (to_load, _) = chunk_view_diff(None, spawn_chunk, initial_radius);
    if !to_load.is_empty() {
        if join_dim == DIM_OVERWORLD {
            // The spawn area is already warm. Include its neighbors to stabilize border light.
            let (preload_with_margin, _) = chunk_view_diff(None, spawn_chunk, initial_radius + 1);
            dim_chunks.ensure_tickets_loaded(&preload_with_margin).await;
        } else {
            // A restart can leave secondary dimensions cold. Start with the saved player chunk
            // and let the dimension's chunk loader stream the surrounding area after login.
            dim_chunks.ensure_tickets_loaded(&to_load).await;
        }
        let encoded = dim_chunks.encode_chunks_batch_parallel(&to_load).await;

        write_with_timeout(framer.write_packet(stream, ids::PLAY_CB_CHUNK_BATCH_START, &[]))
            .await?;
        let sent = encoded.len() as i32;
        for (_, chunk_body) in encoded {
            write_with_timeout(framer.write_packet(
                stream,
                ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT,
                &chunk_body,
            ))
            .await?;
        }
        write_with_timeout(framer.write_packet(
            stream,
            ids::PLAY_CB_CHUNK_BATCH_FINISHED,
            &encode_chunk_batch_finished(sent),
        ))
        .await?;
    }

    Ok(())
}

// A timed-out frame may already be partially on the wire. Propagate the I/O
// error so the caller drops the connection without writing any more frames.
async fn write_with_timeout(write: impl Future<Output = Result<()>>) -> Result<()> {
    tokio::time::timeout(WRITE_TIMEOUT, write)
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "packet write timed out"))?
}

/// Maximum packets coalesced into a single batched wire write.
const MAX_WRITE_BATCH_PACKETS: usize = 64;

const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const DISCONNECT_TIMEOUT: Duration = Duration::from_millis(100);

/// Maximum wire bytes buffered before flushing a coalesced write batch.
const MAX_WRITE_BATCH_BYTES: usize = 256 * 1024;

#[allow(clippy::too_many_arguments)]
async fn run_play_loop(
    stream: TcpStream,
    framer: PacketFramer,
    peer: SocketAddr,
    level: &LevelHandle,
    entity_id: i32,
    server_view_distance: i32,
    mut out_rx: OutboundReceiver,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let (mut read_half, mut write_half) = stream.into_split();
    let (mut pkt_reader, mut pkt_writer) = framer.into_split();
    let mut writer_shutdown = shutdown.clone();
    let (disconnect_tx, mut disconnect_rx) = tokio::sync::oneshot::channel::<String>();

    let mut writer_task = tokio::spawn(async move {
        let mut keepalive_timer = interval(Duration::from_secs(15));
        let overflow = out_rx.overflow_signal();
        keepalive_timer.tick().await; // consume immediate first tick

        let reason = loop {
            if *writer_shutdown.borrow() {
                break "Server closed".to_owned();
            }
            if overflow.is_triggered() {
                break "Outbound packet queue overflow".to_owned();
            }
            tokio::select! {
                _ = overflow.wait() => continue,
                maybe_pkt = out_rx.recv() => {
                    let Some(first) = maybe_pkt else {
                        // Shutdown and channel closure can become ready together.
                        if *writer_shutdown.borrow() || overflow.is_triggered() {
                            continue;
                        }
                        return Ok(());
                    };
                    pkt_writer.encode_into_wire(first.id, &first.body)?;
                    let mut count = 1usize;
                    while count < MAX_WRITE_BATCH_PACKETS
                        && pkt_writer.wire_len() < MAX_WRITE_BATCH_BYTES
                    {
                        match out_rx.try_recv() {
                            Ok(pkt) => {
                                pkt_writer.encode_into_wire(pkt.id, &pkt.body)?;
                                count += 1;
                            }
                            Err(_) => break,
                        }
                    }
                }
                _ = keepalive_timer.tick() => {
                    let ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as i64;
                    pkt_writer.encode_into_wire(ids::PLAY_CB_KEEP_ALIVE, &encode_keep_alive(ts))?;
                }
                Ok(reason) = &mut disconnect_rx => break reason,
                changed = writer_shutdown.changed() => {
                    if changed.is_err() || *writer_shutdown.borrow() {
                        break "Server closed".to_owned();
                    }
                    continue;
                }
            }

            // A cancelled write_all may have sent a partial frame. Drop the socket
            // without retrying the batch or appending a disconnect in that case.
            tokio::select! {
                _ = overflow.wait() => return Ok(()),
                result = write_with_timeout(pkt_writer.flush_wire(&mut write_half)) => result?,

            }
        };
        if let Ok(body) = encode_disconnect(&reason) {
            let _ = tokio::time::timeout(
                DISCONNECT_TIMEOUT,
                pkt_writer.write_packet(&mut write_half, ids::PLAY_CB_DISCONNECT, &body),
            )
            .await;
        }
        Ok(())
    });

    let mut received_position = false;
    let read_res: Result<()> = loop {
        tokio::select! {
            pkt = pkt_reader.read_packet(&mut read_half) => {
                let (pkt_id, body) = match pkt {
                    Ok(v) => v,
                    Err(e) => {
                        if !matches!(e, ProtocolError::ConnectionClosed | ProtocolError::Io(_)) {
                            let _ = disconnect_tx.send(format!("Protocol error: {e}"));
                            let _ = tokio::time::timeout(
                                DISCONNECT_TIMEOUT,
                                &mut writer_task,
                            )
                            .await;
                        }
                        break Err(e);
                    }
                };
                if let Err(e) = dispatch_play_packet(
                    &mut received_position,
                    peer,
                    level,
                    entity_id,
                    server_view_distance,
                    pkt_id,
                    &body,
                ) {
                    let _ = disconnect_tx.send(format!("Protocol error: {e}"));
                    let _ = tokio::time::timeout(DISCONNECT_TIMEOUT, &mut writer_task).await;
                    break Err(e);
                }
            }
            writer_res = &mut writer_task => {
                break match writer_res {
                    Ok(res) => res,
                    Err(_) => Ok(()),
                };
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    let _ = tokio::time::timeout(DISCONNECT_TIMEOUT, &mut writer_task).await;
                    break Ok(());
                }
            }
        }
    };

    writer_task.abort();
    read_res
}

// Protocol 777 frames client ticks explicitly. TCP batches can contain several
// complete ticks, so a server tick or a socket read cannot reset this flag.
fn check_position_order(received: &mut bool, id: i32) -> Result<()> {
    match id {
        ids::PLAY_SB_CLIENT_TICK_END => *received = false,
        ids::PLAY_SB_MOVE_PLAYER_POS | ids::PLAY_SB_MOVE_PLAYER_POS_ROT => {
            if *received {
                return Err(ProtocolError::InvalidData(
                    "multiple positions in a client tick".into(),
                ));
            }
            *received = true;
        }
        _ => {}
    }
    Ok(())
}

fn dispatch_play_packet(
    received_position: &mut bool,
    peer: SocketAddr,
    level: &LevelHandle,
    entity_id: i32,
    server_view_distance: i32,
    pkt_id: i32,
    body: &[u8],
) -> Result<()> {
    check_position_order(received_position, pkt_id)?;
    match pkt_id {
        ids::PLAY_SB_CLIENT_TICK_END => {}
        ids::PLAY_SB_KEEP_ALIVE => {
            let _id = decode_keep_alive(body)?;
        }
        ids::PLAY_SB_ATTACK => {
            let target_id = decode_attack(body)?;
            level.send(LevelAction::PlayerAttack {
                attacker_id: entity_id,
                target_id,
            });
        }
        ids::PLAY_SB_CLIENT_COMMAND => {
            let action_id = decode_client_command(body)?;
            if action_id == 0 {
                // PERFORM_RESPAWN
                level.send(LevelAction::PlayerRespawn { entity_id });
            }
        }
        ids::PLAY_SB_CLIENT_INFORMATION => {
            let info = decode_client_information(body)?;
            let effective_vd = i32::from(info.view_distance)
                .clamp(0, 16)
                .min(server_view_distance);
            level.send(LevelAction::PlayerClientInfo {
                entity_id,
                skin_parts: info.skin_parts,
                main_hand: info.main_hand,
                view_distance: Some(effective_vd),
            });
        }
        ids::PLAY_SB_CHAT => {
            let message = decode_chat_message(body)?;
            level.send(LevelAction::PlayerChat { entity_id, message });
        }
        ids::PLAY_SB_CHAT_COMMAND | ids::PLAY_SB_CHAT_COMMAND_SIGNED => {
            let command = decode_chat_command(body)?;
            level.send(LevelAction::PlayerCommand { entity_id, command });
        }
        ids::PLAY_SB_MOVE_PLAYER_POS => {
            let mv = ServerboundMovePlayerPos::decode(body)?;
            level.send(LevelAction::PlayerMovePacket {
                entity_id,
                position: mv.position,
                yaw: None,
                pitch: None,
                flags: mv.flags,
            });
        }
        ids::PLAY_SB_MOVE_PLAYER_POS_ROT => {
            let mv = ServerboundMovePlayerPosRot::decode(body)?;
            level.send(LevelAction::PlayerMovePacket {
                entity_id,
                position: mv.position,
                yaw: Some(mv.yaw),
                pitch: Some(mv.pitch),
                flags: mv.flags,
            });
        }
        ids::PLAY_SB_MOVE_PLAYER_ROT => {
            let mv = ServerboundMovePlayerRot::decode(body)?;
            level.send(LevelAction::PlayerMoveStatus {
                entity_id,
                yaw: Some(mv.yaw),
                pitch: Some(mv.pitch),
                on_ground: (mv.flags & 1) != 0,
            });
        }
        ids::PLAY_SB_MOVE_PLAYER_STATUS_ONLY => {
            let mv = ServerboundMovePlayerStatusOnly::decode(body)?;
            level.send(LevelAction::PlayerMoveStatus {
                entity_id,
                yaw: None,
                pitch: None,
                on_ground: (mv.flags & 1) != 0,
            });
        }
        ids::PLAY_SB_PLAYER_ACTION => {
            let action = ServerboundPlayerAction::decode(body)?;
            match action.action {
                ServerboundPlayerAction::START_DESTROY_BLOCK
                | ServerboundPlayerAction::CHANGE_DESTROY_DIRECTION
                | ServerboundPlayerAction::ABORT_DESTROY_BLOCK
                | ServerboundPlayerAction::STOP_DESTROY_BLOCK => {
                    level.send(LevelAction::PlayerBreakBlock {
                        entity_id,
                        action: action.action,
                        pos: action.pos,
                        sequence: action.sequence,
                    });
                }
                ServerboundPlayerAction::DROP_ITEM => {
                    level.send(LevelAction::PlayerDropItem {
                        entity_id,
                        all: false,
                    });
                }
                ServerboundPlayerAction::DROP_ALL_ITEMS => {
                    level.send(LevelAction::PlayerDropItem {
                        entity_id,
                        all: true,
                    });
                }
                ServerboundPlayerAction::SWAP_ITEM_WITH_OFFHAND => {
                    level.send(LevelAction::PlayerSwapHands { entity_id });
                }
                ServerboundPlayerAction::RELEASE_USE_ITEM => {
                    level.send(LevelAction::PlayerReleaseUse { entity_id });
                }
                _ => {}
            }
        }
        ids::PLAY_SB_USE_ITEM_ON => {
            level.send(LevelAction::PlayerUseItemOn {
                entity_id,
                packet: ServerboundUseItemOn::decode(body)?,
            });
        }
        ids::PLAY_SB_USE_ITEM => {
            let use_item = ServerboundUseItem::decode(body)?;
            level.send(LevelAction::PlayerUseItem {
                entity_id,
                hand: use_item.hand,
                sequence: use_item.sequence,
                y_rot: use_item.y_rot,
                x_rot: use_item.x_rot,
            });
        }
        ids::PLAY_SB_PLAYER_INPUT => {
            let input = ServerboundPlayerInput::decode(body)?;
            level.send(LevelAction::PlayerInput {
                entity_id,
                flags: input.flags,
            });
        }
        ids::PLAY_SB_PLAYER_COMMAND => {
            let cmd = ServerboundPlayerCommand::decode(body)?;
            level.send(LevelAction::PlayerCommandState {
                entity_id,
                action: cmd.action,
                data: cmd.data,
            });
        }
        ids::PLAY_SB_PUNCH => {
            decode_punch(body)?;
            level.send(LevelAction::PlayerPunch { entity_id });
        }
        ids::PLAY_SB_PLAYER_ABILITIES => {
            let flags = decode_player_abilities(body)?;
            level.send(LevelAction::PlayerAbilities { entity_id, flags });
        }
        ids::PLAY_SB_CONTAINER_CLOSE => {
            let container_id = decode_container_close(body)?;
            level.send(LevelAction::PlayerContainerClose {
                entity_id,
                container_id,
            });
        }
        ids::PLAY_SB_PLACE_RECIPE => {
            let recipe = ServerboundPlaceRecipe::decode(body)?;
            level.send(LevelAction::PlayerPlaceRecipe {
                entity_id,
                container_id: recipe.container_id,
                recipe_display_id: recipe.recipe_display_id,
                use_max_items: recipe.use_max_items,
            });
        }
        ids::PLAY_SB_SIGN_UPDATE => {
            let sign = ServerboundSignUpdate::decode(body)?;
            level.send(LevelAction::PlayerSignUpdate {
                entity_id,
                pos: sign.pos,
                is_front_text: sign.is_front_text,
                lines: sign.lines,
            });
        }
        ids::PLAY_SB_RENAME_ITEM => {
            let name = decode_rename_item(body)?;
            level.send(LevelAction::PlayerRenameItem { entity_id, name });
        }
        ids::PLAY_SB_SET_BEACON => {
            let (primary, secondary) = decode_set_beacon(body)?;
            level.send(LevelAction::PlayerSetBeacon {
                entity_id,
                primary,
                secondary,
            });
        }
        ids::PLAY_SB_SELECT_TRADE => {
            let slot = decode_select_trade(body)?;
            level.send(LevelAction::PlayerSelectTrade { entity_id, slot });
        }
        ids::PLAY_SB_MOVE_VEHICLE => {
            let (position, yaw, pitch, on_ground) = decode_move_vehicle(body)?;
            level.send(LevelAction::PlayerMoveVehicle {
                entity_id,
                position,
                yaw,
                pitch,
                on_ground,
            });
        }
        ids::PLAY_SB_PADDLE_BOAT => {
            let (left, right) = decode_paddle_boat(body)?;
            level.send(LevelAction::PlayerPaddleBoat {
                entity_id,
                left,
                right,
            });
        }
        ids::PLAY_SB_CONTAINER_BUTTON_CLICK => {
            let click = ServerboundContainerButtonClick::decode(body)?;
            level.send(LevelAction::PlayerContainerButtonClick {
                entity_id,
                container_id: click.container_id,
                button_id: click.button_id,
            });
        }
        ids::PLAY_SB_INTERACT => {
            let interact = ServerboundInteract::decode(body)?;
            level.send(LevelAction::PlayerInteract {
                entity_id,
                target_id: interact.entity_id,
                hand: interact.hand,
            });
        }
        ids::PLAY_SB_SET_CARRIED_ITEM => {
            let slot = decode_set_carried_item(body)?;
            level.send(LevelAction::PlayerSelectSlot { entity_id, slot });
        }
        ids::PLAY_SB_SET_CREATIVE_MODE_SLOT => {
            let pkt = ServerboundSetCreativeModeSlot::decode(body)?;
            level.send(LevelAction::PlayerSetCreativeSlot {
                entity_id,
                slot: pkt.slot,
                stack: pkt.stack,
            });
        }
        ids::PLAY_SB_CONTAINER_CLICK => {
            let click = ServerboundContainerClick::decode(body)?;
            level.send(LevelAction::PlayerContainerClick {
                entity_id,
                container_id: click.container_id,
                state_id: click.state_id,
                slot: click.slot,
                button: click.button,
                mode: click.mode,
            });
        }
        ids::PLAY_SB_ACCEPT_TELEPORTATION => {
            let teleport_id = decode_accept_teleportation(body)?;
            level.send(LevelAction::PlayerAcceptTeleport {
                entity_id,
                teleport_id,
            });
        }
        ids::PLAY_SB_CHUNK_BATCH_RECEIVED => {
            if let Ok(desired_chunks_per_tick) = PacketReader::new(body).read_f32() {
                level.send(LevelAction::PlayerChunkBatchReceived {
                    entity_id,
                    desired_chunks_per_tick,
                });
            }
        }
        other => {
            debug!(%peer, packet_id = other, "play packet received");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{OutboundPacket, ServerLevel, TickMetrics};
    use crate::world::SuperflatGenerator;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn bucket_packet_pair_pours_and_scoops_once() {
        use crate::core::{BlockPos, Direction, GameRegistries};
        use crate::entity::{GameMode, ItemStack, OFFHAND_SLOT};
        use crate::server::level::outbound_channel;
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let (mut level, handle) = ServerLevel::new(
            chunks,
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(100)),
            watch::channel(false).0,
        );
        let (tx, mut rx) = outbound_channel();
        handle.send(LevelAction::PlayerJoin {
            entity_id: 1,
            uuid: Uuid::new_v4(),
            name: "Bucket".into(),
            properties: vec![],
            view_distance: 1,
            tx,
        });
        level.tick().await;
        let regs = GameRegistries::global();
        let floor = BlockPos::new(4, -49, 4);
        let target = floor.relative(Direction::Up);
        level
            .set_world_block(floor, regs.block_state_id("minecraft:stone").unwrap())
            .await;
        level.set_entity_position(1, Vec3::new(4.5, -48., 4.5));
        let send = |id, body: Vec<u8>| {
            dispatch_play_packet(
                &mut false,
                "127.0.0.1:12345".parse().unwrap(),
                &handle,
                1,
                1,
                id,
                &body,
            )
            .unwrap();
        };
        let mut sequence = 0;
        let slab = regs.block_state_id("minecraft:stone_slab").unwrap();
        let table = crate::core::BlockStateTable::global();
        let mut props = table.properties(slab);
        props
            .iter_mut()
            .find(|(k, _)| k == "waterlogged")
            .unwrap()
            .1 = "true".into();
        let wet = table.state_id("minecraft:stone_slab", &props).unwrap();
        let water = regs.block_state_id("minecraft:water").unwrap();
        let lava = regs.block_state_id("minecraft:lava").unwrap();
        for (hand, mode, dry, full, filled) in [
            (0, GameMode::Survival, 0, water, "minecraft:water_bucket"),
            (1, GameMode::Survival, 0, lava, "minecraft:lava_bucket"),
            (0, GameMode::Survival, slab, wet, "minecraft:water_bucket"),
            (0, GameMode::Creative, 0, lava, "minecraft:lava_bucket"),
        ] {
            let slot = if hand == 1 { OFFHAND_SLOT } else { 36 };
            level.set_world_block(target, dry).await;
            level
                .with_player_mut(1, |p| {
                    p.game_mode = mode;
                    p.inventory.selected_hotbar = 0;
                    p.inventory
                        .set(slot, ItemStack::from_name(filled, 1).unwrap());
                })
                .unwrap();
            for pouring in [true, false] {
                if mode == GameMode::Creative && !pouring {
                    level
                        .with_player_mut(1, |p| {
                            p.inventory
                                .set(slot, ItemStack::from_name("minecraft:bucket", 1).unwrap())
                        })
                        .unwrap();
                }
                sequence += 1;
                send(
                    ids::PLAY_SB_USE_ITEM_ON,
                    ServerboundUseItemOn {
                        hand,
                        pos: if dry == 0 { floor } else { target },
                        direction: Direction::Up,
                        click_x: 0.5,
                        click_y: 1.,
                        click_z: 0.5,
                        inside: false,
                        world_border: false,
                        sequence,
                    }
                    .encode(),
                );
                // Both packets may arrive within a single tick or straddle a tick.
                if hand == 1 {
                    level.tick().await;
                    assert_eq!(
                        level.get_world_block(target).await,
                        if pouring { dry } else { full }
                    );
                }
                sequence += 1;
                send(
                    ids::PLAY_SB_USE_ITEM,
                    ServerboundUseItem {
                        hand,
                        sequence,
                        y_rot: 0.,
                        x_rot: 90.,
                    }
                    .encode(),
                );
                level.tick().await;
                assert_eq!(
                    level.get_world_block(target).await,
                    if pouring { full } else { dry },
                    "{filled} pouring={pouring}"
                );
                let held = level
                    .with_player(1, |p| p.inventory.get(slot).item_id)
                    .unwrap();
                assert_eq!(
                    held,
                    regs.item_id(if pouring == (mode == GameMode::Survival) {
                        "minecraft:bucket"
                    } else {
                        filled
                    })
                    .unwrap()
                );
                let acks: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
                    .filter(|p| p.id == ids::PLAY_CB_BLOCK_CHANGED_ACK)
                    .map(|p| PacketReader::new(&p.body).read_varint().unwrap())
                    .collect();
                assert_eq!(acks, [sequence - 1, sequence]);
            }
        }
    }

    #[test]
    fn position_order_resets_only_on_client_tick_end() {
        let mut received = false;
        for id in [
            ids::PLAY_SB_MOVE_PLAYER_POS,
            ids::PLAY_SB_MOVE_PLAYER_ROT,
            ids::PLAY_SB_MOVE_PLAYER_STATUS_ONLY,
            ids::PLAY_SB_ACCEPT_TELEPORTATION,
        ] {
            check_position_order(&mut received, id).unwrap();
        }
        assert!(check_position_order(&mut received, ids::PLAY_SB_MOVE_PLAYER_POS_ROT).is_err());
        check_position_order(&mut received, ids::PLAY_SB_CLIENT_TICK_END).unwrap();
        check_position_order(&mut received, ids::PLAY_SB_MOVE_PLAYER_POS_ROT).unwrap();
    }

    #[test]
    fn registry_data_keeps_cave_ambient_sound_attributes_without_known_pack() {
        use crate::nbt::NbtTag;

        let data_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/vanilla/26.3/data");
        let synced = RuntimeSynchronizedData::load_from_datapack(&data_dir);
        let dim_type = synced
            .registries
            .iter()
            .find(|r| r.registry.to_string() == "minecraft:dimension_type")
            .expect("dimension_type registry");
        let overworld_idx = dim_type
            .entries
            .iter()
            .position(|id| id.to_string() == "minecraft:overworld")
            .expect("overworld dimension_type");

        let decode_overworld = |accepted: bool| -> Option<NbtTag> {
            let entries = registry_entries_for_client(dim_type, accepted);
            let body = encode_registry_data(&dim_type.registry, &entries).unwrap();
            let mut r = PacketReader::new(&body);
            assert_eq!(
                r.read_identifier().unwrap().to_string(),
                "minecraft:dimension_type"
            );
            let count = r.read_varint().unwrap() as usize;
            assert_eq!(count, dim_type.entries.len());
            let mut overworld_data = None;
            let mut saw_overworld = false;
            for idx in 0..count {
                let id = r.read_identifier().unwrap();
                let has_data = r.read_bool().unwrap();
                let data = if has_data {
                    r.read_network_nbt().unwrap()
                } else {
                    None
                };
                if accepted {
                    assert!(!has_data, "accepted known pack must omit all payloads");
                } else {
                    assert!(has_data, "unacknowledged known pack must send entry NBT");
                }
                if idx == overworld_idx {
                    assert_eq!(id.to_string(), "minecraft:overworld");
                    saw_overworld = true;
                    overworld_data = data;
                }
            }
            assert!(saw_overworld);
            assert_eq!(r.remaining(), 0);
            overworld_data
        };

        assert!(decode_overworld(true).is_none());
        let Some(NbtTag::Compound(root)) = decode_overworld(false) else {
            panic!("missing overworld NBT payload without known pack");
        };
        let attributes = root
            .get_compound("attributes")
            .expect("attributes compound");
        let ambient = attributes
            .get_compound("minecraft:audio/ambient_sounds")
            .expect("audio/ambient_sounds attribute");
        let mood = ambient.get_compound("mood").expect("cave mood sound");
        assert_eq!(mood.get_string("sound"), Some("minecraft:ambient.cave"));
        assert_eq!(mood.get_int("block_search_extent"), Some(8));
        assert_eq!(mood.get_int("tick_delay"), Some(6000));
    }

    #[tokio::test]
    async fn shutdown_sends_disconnect_when_outbound_channel_closes() {
        // Exercise both select orderings when shutdown and channel closure are ready.
        for _ in 0..32 {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut client = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (stream, peer) = listener.accept().await.unwrap();
            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let (_level, level_handle) = ServerLevel::new(
                Arc::new(ChunkManager::in_memory(Arc::new(
                    SuperflatGenerator::default(),
                ))),
                Arc::new(TickMetrics::default()),
                Arc::new(AtomicI32::new(1)),
                shutdown_tx.clone(),
            );
            let (out_tx, out_rx) = outbound_channel();
            let task = tokio::spawn(async move {
                run_play_loop(
                    stream,
                    PacketFramer::new(),
                    peer,
                    &level_handle,
                    1,
                    0,
                    out_rx,
                    shutdown_rx,
                )
                .await
            });
            let mut framer = PacketFramer::new();
            // Wait until the writer has started and is receiving outbound packets.
            out_tx
                .send(OutboundPacket::new(
                    ids::PLAY_CB_KEEP_ALIVE,
                    encode_keep_alive(1),
                ))
                .unwrap();
            let (id, _) = framer.read_packet(&mut client).await.unwrap();
            assert_eq!(id, ids::PLAY_CB_KEEP_ALIVE);
            shutdown_tx.send(true).unwrap();
            drop(out_tx);
            let (id, body) =
                tokio::time::timeout(Duration::from_secs(3), framer.read_packet(&mut client))
                    .await
                    .unwrap()
                    .expect("shutdown must send a disconnect before closing TCP");
            assert_eq!(id, ids::PLAY_CB_DISCONNECT);
            assert_eq!(
                crate::protocol::packets::decode_disconnect(&body).unwrap(),
                "Server closed"
            );
            task.await.unwrap().unwrap();
        }
    }

    async fn stalled_tcp_write(trigger_overflow: bool) {
        use crate::server::level::{OutboundSendError, outbound_channel_with_limits};
        use tokio::net::TcpSocket;

        let server = TcpSocket::new_v4().unwrap();
        server.set_send_buffer_size(4096).unwrap();
        server.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = server.listen(1).unwrap();
        let socket = TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(4096).unwrap();
        let client = socket
            .connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (stream, peer) = listener.accept().await.unwrap();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (_level, handle) = ServerLevel::new(
            Arc::new(ChunkManager::in_memory(Arc::new(
                SuperflatGenerator::default(),
            ))),
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(1)),
            shutdown_tx,
        );
        const PAYLOAD: usize = 1024 * 1024;
        let (tx, rx) = outbound_channel_with_limits(1, PAYLOAD);
        tx.send(OutboundPacket::new(1, vec![0; PAYLOAD])).unwrap();
        let task = tokio::spawn(async move {
            run_play_loop(
                stream,
                PacketFramer::new(),
                peer,
                &handle,
                1,
                0,
                rx,
                shutdown_rx,
            )
            .await
        });

        // Wait for a real partial write without draining the peer's receive window.
        let slack = Duration::from_secs(2);
        let n = tokio::time::timeout(slack, client.peek(&mut [0]))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(tx.queued_packets(), 0);
        if trigger_overflow {
            tx.send(OutboundPacket::new(2, vec![1])).unwrap();
            assert_eq!(
                tx.send(OutboundPacket::new(3, vec![1])),
                Err(OutboundSendError::Overflow)
            );
            tokio::time::timeout(slack, task)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        } else {
            let err = tokio::time::timeout(WRITE_TIMEOUT + slack, task)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert!(
                matches!(err, ProtocolError::Io(e) if e.kind() == std::io::ErrorKind::TimedOut)
            );
            assert!(!tx.is_overflowed());
        }
        assert!(tx.is_closed());
    }

    #[tokio::test]
    async fn overflow_interrupts_stalled_tcp_write() {
        stalled_tcp_write(true).await;
    }

    #[tokio::test]
    async fn stalled_tcp_write_times_out_even_without_overflow() {
        stalled_tcp_write(false).await;
    }

    #[tokio::test]
    async fn overflow_sends_disconnect_and_closes_writer() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (stream, peer) = listener.accept().await.unwrap();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (_level, level_handle) = ServerLevel::new(
            Arc::new(ChunkManager::in_memory(Arc::new(
                SuperflatGenerator::default(),
            ))),
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(1)),
            shutdown_tx,
        );
        let (out_tx, out_rx) = crate::server::level::outbound_channel_with_limits(2, 1024);
        // Trigger overflow before starting the writer loop so it immediately sends Disconnect.
        assert!(
            out_tx
                .send(OutboundPacket::new(
                    ids::PLAY_CB_KEEP_ALIVE,
                    encode_keep_alive(1),
                ))
                .is_ok()
        );
        assert!(
            out_tx
                .send(OutboundPacket::new(
                    ids::PLAY_CB_KEEP_ALIVE,
                    encode_keep_alive(2),
                ))
                .is_ok()
        );
        assert_eq!(
            out_tx.send(OutboundPacket::new(
                ids::PLAY_CB_KEEP_ALIVE,
                encode_keep_alive(3),
            )),
            Err(crate::server::level::OutboundSendError::Overflow)
        );
        let task = tokio::spawn(async move {
            run_play_loop(
                stream,
                PacketFramer::new(),
                peer,
                &level_handle,
                1,
                0,
                out_rx,
                shutdown_rx,
            )
            .await
        });
        let mut framer = PacketFramer::new();
        let (id, body) =
            tokio::time::timeout(Duration::from_secs(3), framer.read_packet(&mut client))
                .await
                .unwrap()
                .expect("overflow must send a disconnect before closing TCP");
        assert_eq!(id, ids::PLAY_CB_DISCONNECT);
        assert_eq!(
            crate::protocol::packets::decode_disconnect(&body).unwrap(),
            "Outbound packet queue overflow"
        );
        task.await.unwrap().unwrap();
    }
}
