//! Async Minecraft server runtime (`net.minecraft.server`).

pub mod auth;
pub mod command;
pub mod config;
pub mod connection;
pub mod level;
pub mod tick;

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::core::{MC_VERSION, PROTOCOL_VERSION, TICKS_PER_SECOND, WORLD_VERSION};
use crate::world::{ChunkManager, SuperflatGenerator};

pub use auth::{DEFAULT_SESSION_SERVER_URL, MojangAuthClient, VerifiedProfile};
pub use command::{CommandTree, execute_command, permission};
pub use config::ServerConfig;
pub use connection::SharedServerState;
pub use level::{LevelAction, LevelHandle, OutboundPacket, ServerLevel};
pub use tick::TickMetrics;

/// Top-level async ZCraft server instance.
pub struct ZCraftServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    shared: Arc<SharedServerState>,
    level: ServerLevel,
    metrics: Arc<TickMetrics>,
    internal_shutdown_rx: watch::Receiver<bool>,
}

impl ZCraftServer {
    pub async fn bind(config: ServerConfig) -> io::Result<Self> {
        let metrics = Arc::new(TickMetrics::default());
        let (internal_shutdown_tx, internal_shutdown_rx) = watch::channel(false);

        let generator = Arc::new(SuperflatGenerator::default());
        let chunks = match &config.region_dir {
            Some(dir) => ChunkManager::with_region_dir(dir.clone(), generator)
                .map_err(|e| io::Error::other(format!("failed to open region dir: {e}")))?,
            None => ChunkManager::in_memory(generator),
        };
        let chunks = Arc::new(chunks);

        let next_entity_id = Arc::new(AtomicI32::new(1));
        let (level, level_handle) = ServerLevel::new(
            Arc::clone(&chunks),
            Arc::clone(&metrics),
            Arc::clone(&next_entity_id),
            internal_shutdown_tx.clone(),
        );

        let shared = SharedServerState::new(
            config.clone(),
            chunks,
            level_handle,
            next_entity_id,
            internal_shutdown_tx,
        )
        .map_err(|e| io::Error::other(format!("failed to initialize server state: {e}")))?;

        let listener = TcpListener::bind(config.bind_addr).await?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            listener,
            local_addr,
            shared: Arc::new(shared),
            level,
            metrics,
            internal_shutdown_rx,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn metrics(&self) -> Arc<TickMetrics> {
        Arc::clone(&self.metrics)
    }

    /// Mutable access to the server's synchronous `EventBus` for registering listeners before `run`.
    pub fn events_mut(&mut self) -> &mut crate::api::EventBus {
        self.level.events_mut()
    }

    /// Runs the accept loop and `ServerLevel` 20 TPS tick loop until shutdown or `/stop`.
    pub async fn run(mut self, mut external_shutdown: watch::Receiver<bool>) -> io::Result<()> {
        info!(
            addr = %self.local_addr,
            mc = MC_VERSION,
            protocol = PROTOCOL_VERSION,
            world_version = WORLD_VERSION,
            tps = TICKS_PER_SECOND,
            online_mode = self.shared.config.online_mode,
            "ZCraft server listening"
        );

        let shutdown_rx = self.internal_shutdown_rx.clone();
        let level_handle = tokio::spawn(self.level.run(shutdown_rx.clone()));

        loop {
            tokio::select! {
                accepted = self.listener.accept() => {
                    match accepted {
                        Ok((stream, peer)) => {
                            let shared = Arc::clone(&self.shared);
                            let conn_shutdown = shutdown_rx.clone();
                            tokio::spawn(async move {
                                let _ = connection::handle_connection(stream, peer, shared, conn_shutdown).await;
                            });
                        }
                        Err(e) => {
                            warn!(error = %e, "failed to accept TCP connection");
                        }
                    }
                }
                changed = external_shutdown.changed() => {
                    if changed.is_err() || *external_shutdown.borrow() {
                        self.shared.request_shutdown();
                        break;
                    }
                }
                changed = self.internal_shutdown_rx.changed() => {
                    if changed.is_err() || *self.internal_shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }

        let _ = level_handle.await;
        match self.shared.chunks.save_dirty_chunks().await {
            Ok(saved) if saved > 0 => info!(saved, "saved dirty chunks on shutdown"),
            Ok(_) => {}
            Err(e) => warn!(error = %e, "failed to save dirty chunks on shutdown"),
        }
        self.shared.chunks.shutdown();
        info!("ZCraft server stopped");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rsa::pkcs8::DecodePublicKey;
    use rsa::{Pkcs1v15Encrypt, RsaPublicKey};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use uuid::Uuid;

    use super::*;
    use crate::core::{BlockPos, ChunkPos, Direction, Vec3};
    use crate::protocol::packets::{
        ClientIntent, ClientIntentionPacket, ClientboundHelloPacket, KnownPack,
        ServerStatusPayload, ServerboundHelloPacket, ServerboundKeyPacket,
        ServerboundMovePlayerPos, ServerboundPlayerAction, ServerboundUseItemOn,
        decode_system_chat, encode_select_known_packs, ids,
    };
    use crate::protocol::{PacketFramer, PacketReader, PacketWriter, minecraft_server_hash};

    #[tokio::test]
    async fn end_to_end_status_ping_and_offline_play_join() {
        let cfg = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            view_distance: 1,
            online_mode: false,
            ..Default::default()
        };
        let server = ZCraftServer::bind(cfg).await.unwrap();
        let addr = server.local_addr();
        let metrics = server.metrics();

        let (tx, rx) = watch::channel(false);
        let server_task = tokio::spawn(async move { server.run(rx).await.unwrap() });

        // 1. Test Status Ping (SLPing)
        {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let mut framer = PacketFramer::new();
            let hs = ClientIntentionPacket {
                protocol_version: PROTOCOL_VERSION,
                host_name: "localhost".to_owned(),
                port: addr.port(),
                intent: ClientIntent::Status,
            };
            framer
                .write_packet(&mut stream, ids::HS_SB_INTENTION, &hs.encode())
                .await
                .unwrap();
            framer
                .write_packet(&mut stream, ids::STATUS_SB_REQUEST, &[])
                .await
                .unwrap();

            let (id, body) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::STATUS_CB_RESPONSE);
            let mut r = PacketReader::new(&body);
            let json = r.read_string(32767).unwrap();
            let status: ServerStatusPayload = serde_json::from_str(&json).unwrap();
            assert_eq!(status.version.protocol, PROTOCOL_VERSION);
            assert_eq!(status.version.name, MC_VERSION);

            framer
                .write_packet(
                    &mut stream,
                    ids::STATUS_SB_PING,
                    &123456789i64.to_be_bytes(),
                )
                .await
                .unwrap();
            let (id, body) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::STATUS_CB_PONG);
            assert_eq!(body, 123456789i64.to_be_bytes());
        }

        // 2. Test full Login -> Configuration -> Play vertical slice
        {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let mut framer = PacketFramer::new();

            let hs = ClientIntentionPacket {
                protocol_version: PROTOCOL_VERSION,
                host_name: "localhost".to_owned(),
                port: addr.port(),
                intent: ClientIntent::Login,
            };
            framer
                .write_packet(&mut stream, ids::HS_SB_INTENTION, &hs.encode())
                .await
                .unwrap();

            let hello = ServerboundHelloPacket {
                name: "Steve".to_owned(),
                profile_id: Uuid::new_v4(),
            };
            framer
                .write_packet(&mut stream, ids::LOGIN_SB_HELLO, &hello.encode())
                .await
                .unwrap();

            // Expect SetCompression
            let (id, body) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::LOGIN_CB_COMPRESSION);
            let threshold = PacketReader::new(&body).read_varint().unwrap() as usize;
            framer.set_compression(Some(threshold));

            // Expect LoginFinished
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::LOGIN_CB_FINISHED);
            framer
                .write_packet(&mut stream, ids::LOGIN_SB_ACKNOWLEDGED, &[])
                .await
                .unwrap();

            // Configuration: Brand + SelectKnownPacks
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::CONFIG_CB_CUSTOM_PAYLOAD);
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::CONFIG_CB_SELECT_KNOWN_PACKS);

            let ack_packs = [KnownPack {
                namespace: "minecraft".to_owned(),
                id: "core".to_owned(),
                version: MC_VERSION.to_owned(),
            }];
            framer
                .write_packet(
                    &mut stream,
                    ids::CONFIG_SB_SELECT_KNOWN_PACKS,
                    &encode_select_known_packs(&ack_packs),
                )
                .await
                .unwrap();

            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::CONFIG_CB_FINISH);
            framer
                .write_packet(&mut stream, ids::CONFIG_SB_FINISH, &[])
                .await
                .unwrap();

            // Play: Login, PlayerPosition, GameEvent(13), SetChunkCacheCenter, ChunkBatchStart, 9 chunks, ChunkBatchFinished
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::PLAY_CB_LOGIN);
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::PLAY_CB_PLAYER_POSITION);
            let (id, body) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::PLAY_CB_GAME_EVENT);
            assert_eq!(body[0], 13);
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::PLAY_CB_SET_CHUNK_CACHE_CENTER);
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::PLAY_CB_CHUNK_BATCH_START);

            for _ in 0..9 {
                let (id, _) = framer.read_packet(&mut stream).await.unwrap();
                assert_eq!(id, ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT);
            }
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::PLAY_CB_CHUNK_BATCH_FINISHED);
            // Expect self PlayerInfoUpdate
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE);

            // Move player into chunk (1, 0): expect SetChunkCacheCenter(1, 0),
            // 3 ForgetLevelChunk (x=-1), ChunkBatchStart, 3 LevelChunkWithLight (x=2), ChunkBatchFinished
            let move_pkt = ServerboundMovePlayerPos {
                position: Vec3::new(20.0, -48.0, 0.5),
                flags: 1,
            };
            framer
                .write_packet(
                    &mut stream,
                    ids::PLAY_SB_MOVE_PLAYER_POS,
                    &move_pkt.encode(),
                )
                .await
                .unwrap();

            let (id, body) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::PLAY_CB_SET_CHUNK_CACHE_CENTER);
            let mut r = PacketReader::new(&body);
            assert_eq!(r.read_varint().unwrap(), 1);
            assert_eq!(r.read_varint().unwrap(), 0);

            for _ in 0..3 {
                let (id, body) = framer.read_packet(&mut stream).await.unwrap();
                assert_eq!(id, ids::PLAY_CB_FORGET_LEVEL_CHUNK);
                let pos = ChunkPos::from_long(PacketReader::new(&body).read_i64().unwrap());
                assert_eq!(pos.x, -1);
            }

            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::PLAY_CB_CHUNK_BATCH_START);
            for _ in 0..3 {
                let (id, body) = framer.read_packet(&mut stream).await.unwrap();
                assert_eq!(id, ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT);
                let mut r = PacketReader::new(&body);
                assert_eq!(r.read_i32().unwrap(), 2);
            }
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::PLAY_CB_CHUNK_BATCH_FINISHED);
        }

        assert!(metrics.ticks() >= 1);

        let _ = tx.send(true);
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn end_to_end_online_mode_rsa_aes_and_mojang_auth() {
        // Spawn a local mock Mojang session server supporting 2 requests:
        // 1) "VerifiedPlayer" -> 200 OK with UUID + signed textures property
        // 2) "PiratePlayer"   -> 204 No Content (rejected)
        let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = mock_listener.local_addr().unwrap();
        let verified_uuid = Uuid::parse_str("069a79f4-44e9-4726-a5be-fca90e38aaf5").unwrap();

        let mock_task = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = mock_listener.accept().await.unwrap();
                let mut req_buf = vec![0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");

                if first_line.contains("username=VerifiedPlayer&serverId=") {
                    let body = format!(
                        r#"{{"id":"{}","name":"VerifiedPlayer","properties":[{{"name":"textures","value":"e30=","signature":"sig123"}}]}}"#,
                        verified_uuid.simple()
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    let resp =
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    sock.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });

        let cfg = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            view_distance: 0,
            online_mode: true,
            session_server_url: format!("http://{mock_addr}"),
            ..Default::default()
        };
        let server = ZCraftServer::bind(cfg).await.unwrap();
        let addr = server.local_addr();

        let (tx, rx) = watch::channel(false);
        let server_task = tokio::spawn(async move { server.run(rx).await.unwrap() });

        // Case 1: Valid online-mode player completes RSA -> AES-CFB8 -> Mojang auth -> LoginFinished
        {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let mut framer = PacketFramer::new();

            let hs = ClientIntentionPacket {
                protocol_version: PROTOCOL_VERSION,
                host_name: "localhost".to_owned(),
                port: addr.port(),
                intent: ClientIntent::Login,
            };
            framer
                .write_packet(&mut stream, ids::HS_SB_INTENTION, &hs.encode())
                .await
                .unwrap();

            let hello = ServerboundHelloPacket {
                name: "VerifiedPlayer".to_owned(),
                profile_id: verified_uuid,
            };
            framer
                .write_packet(&mut stream, ids::LOGIN_SB_HELLO, &hello.encode())
                .await
                .unwrap();

            // Receive ClientboundHelloPacket (Encryption Request)
            let (id, body) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::LOGIN_CB_HELLO);
            let enc_req = ClientboundHelloPacket::decode(&body).unwrap();
            assert!(enc_req.should_authenticate);
            assert_eq!(enc_req.challenge.len(), 4);

            // Encrypt 16-byte shared secret and challenge with server's RSA public key
            let pub_key = RsaPublicKey::from_public_key_der(&enc_req.public_key).unwrap();
            let shared_secret = [0x5Au8; 16];
            let mut rng = rand::thread_rng();
            let encrypted_secret = pub_key
                .encrypt(&mut rng, Pkcs1v15Encrypt, &shared_secret)
                .unwrap();
            let encrypted_challenge = pub_key
                .encrypt(&mut rng, Pkcs1v15Encrypt, &enc_req.challenge)
                .unwrap();

            // Sanity-check server hash computation is non-empty
            assert!(
                !minecraft_server_hash(&enc_req.server_id, &shared_secret, &enc_req.public_key)
                    .is_empty()
            );

            let key_pkt = ServerboundKeyPacket {
                encrypted_secret,
                encrypted_challenge,
            };
            framer
                .write_packet(&mut stream, ids::LOGIN_SB_KEY, &key_pkt.encode())
                .await
                .unwrap();

            // Enable AES-128-CFB8 on client side immediately after sending Key packet
            framer.enable_encryption(&shared_secret);

            // Expect encrypted SetCompression + LoginFinished containing verified UUID & textures property
            let (id, body) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::LOGIN_CB_COMPRESSION);
            let threshold = PacketReader::new(&body).read_varint().unwrap() as usize;
            framer.set_compression(Some(threshold));

            let (id, body) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::LOGIN_CB_FINISHED);
            let mut r = PacketReader::new(&body);
            assert_eq!(r.read_uuid().unwrap(), verified_uuid);
            assert_eq!(r.read_string(16).unwrap(), "VerifiedPlayer");
            assert_eq!(r.read_varint().unwrap(), 1); // 1 property ("textures")
            assert_eq!(r.read_string(64).unwrap(), "textures");
            assert_eq!(r.read_string(32767).unwrap(), "e30=");
            assert!(r.read_bool().unwrap());
            assert_eq!(r.read_string(1024).unwrap(), "sig123");
            let _session_id = r.read_uuid().unwrap();
            assert_eq!(r.remaining(), 0);
        }

        // Case 2: Unverified player receives encrypted LoginDisconnect
        {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let mut framer = PacketFramer::new();

            let hs = ClientIntentionPacket {
                protocol_version: PROTOCOL_VERSION,
                host_name: "localhost".to_owned(),
                port: addr.port(),
                intent: ClientIntent::Login,
            };
            framer
                .write_packet(&mut stream, ids::HS_SB_INTENTION, &hs.encode())
                .await
                .unwrap();

            let hello = ServerboundHelloPacket {
                name: "PiratePlayer".to_owned(),
                profile_id: Uuid::new_v4(),
            };
            framer
                .write_packet(&mut stream, ids::LOGIN_SB_HELLO, &hello.encode())
                .await
                .unwrap();

            let (id, body) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::LOGIN_CB_HELLO);
            let enc_req = ClientboundHelloPacket::decode(&body).unwrap();

            let pub_key = RsaPublicKey::from_public_key_der(&enc_req.public_key).unwrap();
            let shared_secret = [0x33u8; 16];
            let mut rng = rand::thread_rng();
            let key_pkt = ServerboundKeyPacket {
                encrypted_secret: pub_key
                    .encrypt(&mut rng, Pkcs1v15Encrypt, &shared_secret)
                    .unwrap(),
                encrypted_challenge: pub_key
                    .encrypt(&mut rng, Pkcs1v15Encrypt, &enc_req.challenge)
                    .unwrap(),
            };
            framer
                .write_packet(&mut stream, ids::LOGIN_SB_KEY, &key_pkt.encode())
                .await
                .unwrap();
            framer.enable_encryption(&shared_secret);

            let (id, body) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::LOGIN_CB_DISCONNECT);
            let reason = PacketReader::new(&body).read_string(32767).unwrap();
            assert!(reason.contains("Failed to verify username!"));
        }

        let _ = tx.send(true);
        server_task.await.unwrap();
        mock_task.await.unwrap();
    }

    async fn join_offline_player(
        addr: SocketAddr,
        name: &str,
        expected_chunks: usize,
    ) -> (TcpStream, PacketFramer) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let mut framer = PacketFramer::new();

        let hs = ClientIntentionPacket {
            protocol_version: PROTOCOL_VERSION,
            host_name: "localhost".to_owned(),
            port: addr.port(),
            intent: ClientIntent::Login,
        };
        framer
            .write_packet(&mut stream, ids::HS_SB_INTENTION, &hs.encode())
            .await
            .unwrap();

        let hello = ServerboundHelloPacket {
            name: name.to_owned(),
            profile_id: Uuid::new_v4(),
        };
        framer
            .write_packet(&mut stream, ids::LOGIN_SB_HELLO, &hello.encode())
            .await
            .unwrap();

        let (id, body) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::LOGIN_CB_COMPRESSION);
        let threshold = PacketReader::new(&body).read_varint().unwrap() as usize;
        framer.set_compression(Some(threshold));

        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::LOGIN_CB_FINISHED);
        framer
            .write_packet(&mut stream, ids::LOGIN_SB_ACKNOWLEDGED, &[])
            .await
            .unwrap();

        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::CONFIG_CB_CUSTOM_PAYLOAD);
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::CONFIG_CB_SELECT_KNOWN_PACKS);

        let ack_packs = [KnownPack {
            namespace: "minecraft".to_owned(),
            id: "core".to_owned(),
            version: MC_VERSION.to_owned(),
        }];
        framer
            .write_packet(
                &mut stream,
                ids::CONFIG_SB_SELECT_KNOWN_PACKS,
                &encode_select_known_packs(&ack_packs),
            )
            .await
            .unwrap();

        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::CONFIG_CB_FINISH);
        framer
            .write_packet(&mut stream, ids::CONFIG_SB_FINISH, &[])
            .await
            .unwrap();

        // Drain initial Play state up through ChunkBatchFinished
        for expected_id in [
            ids::PLAY_CB_LOGIN,
            ids::PLAY_CB_PLAYER_POSITION,
            ids::PLAY_CB_GAME_EVENT,
            ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
            ids::PLAY_CB_CHUNK_BATCH_START,
        ] {
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, expected_id);
        }
        for _ in 0..expected_chunks {
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            assert_eq!(id, ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT);
        }
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_CHUNK_BATCH_FINISHED);

        (stream, framer)
    }

    #[tokio::test]
    async fn end_to_end_two_players_sync_and_block_interaction() {
        let cfg = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            view_distance: 0,
            online_mode: false,
            ..Default::default()
        };
        let server = ZCraftServer::bind(cfg).await.unwrap();
        let addr = server.local_addr();
        let (tx, rx) = watch::channel(false);
        let server_task = tokio::spawn(async move { server.run(rx).await.unwrap() });

        // 1. Alice joins
        let (mut alice_s, mut alice_f) = join_offline_player(addr, "Alice", 1).await;
        let (id, _) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE); // self

        // 2. Bob joins -> Bob sees self + Alice, Alice sees Bob
        let (mut bob_s, mut bob_f) = join_offline_player(addr, "Bob", 1).await;
        let (id, _) = bob_f.read_packet(&mut bob_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE); // Bob self
        let (id, _) = bob_f.read_packet(&mut bob_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE); // Alice info
        let (id, _) = bob_f.read_packet(&mut bob_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_ADD_ENTITY); // Alice entity

        let (id, _) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE); // Bob info
        let (id, _) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_ADD_ENTITY); // Bob entity

        // 3. Alice moves within chunk (0, 0) -> Bob receives EntityPositionSync + RotateHead
        let mv = ServerboundMovePlayerPos {
            position: Vec3::new(3.5, -48.0, 2.5),
            flags: 1,
        };
        alice_f
            .write_packet(&mut alice_s, ids::PLAY_SB_MOVE_PLAYER_POS, &mv.encode())
            .await
            .unwrap();
        let (id, _) = bob_f.read_packet(&mut bob_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_ENTITY_POSITION_SYNC);
        let (id, _) = bob_f.read_packet(&mut bob_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_ROTATE_HEAD);

        // 4. Alice selects hotbar slot 1 (grass_block = 9) and places on top of (0, -49, 0) -> (0, -48, 0)
        alice_f
            .write_packet(
                &mut alice_s,
                ids::PLAY_SB_SET_CARRIED_ITEM,
                &1i16.to_be_bytes(),
            )
            .await
            .unwrap();
        let place = ServerboundUseItemOn {
            hand: 0,
            pos: BlockPos::new(0, -49, 0),
            direction: Direction::Up,
            click_x: 0.5,
            click_y: 1.0,
            click_z: 0.5,
            inside: false,
            world_border: false,
            sequence: 7,
        };
        alice_f
            .write_packet(&mut alice_s, ids::PLAY_SB_USE_ITEM_ON, &place.encode())
            .await
            .unwrap();

        // Alice receives BlockUpdate((0, -48, 0), grass_id) + BlockChangedAck(7)
        let grass_id = crate::core::GameRegistries::global()
            .block_id("minecraft:grass_block")
            .unwrap() as i32;
        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_BLOCK_UPDATE);
        let mut r = PacketReader::new(&body);
        assert_eq!(r.read_block_pos().unwrap(), BlockPos::new(0, -48, 0));
        assert_eq!(r.read_varint().unwrap(), grass_id);
        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_BLOCK_CHANGED_ACK);
        assert_eq!(PacketReader::new(&body).read_varint().unwrap(), 7);

        // Bob also receives BlockUpdate((0, -48, 0), grass_id)
        let (id, body) = bob_f.read_packet(&mut bob_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_BLOCK_UPDATE);
        let mut r = PacketReader::new(&body);
        assert_eq!(r.read_block_pos().unwrap(), BlockPos::new(0, -48, 0));
        assert_eq!(r.read_varint().unwrap(), grass_id);

        // 5. Bob breaks (0, -48, 0) -> both receive BlockUpdate(..., 0), Bob also receives BlockChangedAck(8)
        let dig = ServerboundPlayerAction {
            action: ServerboundPlayerAction::START_DESTROY_BLOCK,
            pos: BlockPos::new(0, -48, 0),
            direction: Direction::Up,
            sequence: 8,
        };
        bob_f
            .write_packet(&mut bob_s, ids::PLAY_SB_PLAYER_ACTION, &dig.encode())
            .await
            .unwrap();

        let (id, body) = bob_f.read_packet(&mut bob_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_BLOCK_UPDATE);
        let mut r = PacketReader::new(&body);
        assert_eq!(r.read_block_pos().unwrap(), BlockPos::new(0, -48, 0));
        assert_eq!(r.read_varint().unwrap(), 0);
        let (id, body) = bob_f.read_packet(&mut bob_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_BLOCK_CHANGED_ACK);
        assert_eq!(PacketReader::new(&body).read_varint().unwrap(), 8);

        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_BLOCK_UPDATE);
        let mut r = PacketReader::new(&body);
        assert_eq!(r.read_block_pos().unwrap(), BlockPos::new(0, -48, 0));
        assert_eq!(r.read_varint().unwrap(), 0);

        // 6. Alice disconnects -> Bob receives RemoveEntities + PlayerInfoRemove
        drop(alice_s);
        let (id, _) = bob_f.read_packet(&mut bob_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_REMOVE_ENTITIES);
        let (id, _) = bob_f.read_packet(&mut bob_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_REMOVE);

        let _ = tx.send(true);
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn end_to_end_chat_and_commands() {
        let cfg = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            view_distance: 0,
            online_mode: false,
            ..Default::default()
        };
        let server = ZCraftServer::bind(cfg).await.unwrap();
        let addr = server.local_addr();
        let (_tx, rx) = watch::channel(false);
        let server_task = tokio::spawn(async move { server.run(rx).await.unwrap() });

        let (mut alice_s, mut alice_f) = join_offline_player(addr, "Alice", 1).await;
        let _ = alice_f.read_packet(&mut alice_s).await.unwrap(); // self info

        let (mut bob_s, mut bob_f) = join_offline_player(addr, "Bob", 1).await;
        for _ in 0..3 {
            let _ = bob_f.read_packet(&mut bob_s).await.unwrap(); // self info, Alice info, Alice entity
        }
        for _ in 0..2 {
            let _ = alice_f.read_packet(&mut alice_s).await.unwrap(); // Bob info, Bob entity
        }

        // 1. Alice sends chat message -> both Alice and Bob receive SystemChat("<Alice> hello")
        let mut chat_w = PacketWriter::new();
        chat_w.write_string("hello");
        alice_f
            .write_packet(&mut alice_s, ids::PLAY_SB_CHAT, chat_w.as_slice())
            .await
            .unwrap();

        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
        assert_eq!(
            decode_system_chat(&body).unwrap(),
            ("<Alice> hello".to_owned(), false)
        );

        let (id, body) = bob_f.read_packet(&mut bob_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
        assert_eq!(
            decode_system_chat(&body).unwrap(),
            ("<Alice> hello".to_owned(), false)
        );

        // 2. /tps
        let mut cmd_w = PacketWriter::new();
        cmd_w.write_string("tps");
        alice_f
            .write_packet(&mut alice_s, ids::PLAY_SB_CHAT_COMMAND, cmd_w.as_slice())
            .await
            .unwrap();
        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
        assert!(
            decode_system_chat(&body)
                .unwrap()
                .0
                .starts_with("TPS: 20.0")
        );

        // 3. /gamemode survival -> GameEvent(3, 0.0) + SystemChat
        let mut cmd_w = PacketWriter::new();
        cmd_w.write_string("gamemode survival");
        alice_f
            .write_packet(&mut alice_s, ids::PLAY_SB_CHAT_COMMAND, cmd_w.as_slice())
            .await
            .unwrap();
        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_GAME_EVENT);
        assert_eq!(body[0], 3);
        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
        assert!(decode_system_chat(&body).unwrap().0.contains("Survival"));

        // 4. /time set noon -> SetTime broadcast to both + SystemChat reply to Alice
        let mut cmd_w = PacketWriter::new();
        cmd_w.write_string("time set noon");
        alice_f
            .write_packet(&mut alice_s, ids::PLAY_SB_CHAT_COMMAND, cmd_w.as_slice())
            .await
            .unwrap();
        let (id, _) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SET_TIME);
        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
        assert_eq!(decode_system_chat(&body).unwrap().0, "Set the time to 6000");
        let (id, _) = bob_f.read_packet(&mut bob_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SET_TIME);

        // 5. /save-all
        let mut cmd_w = PacketWriter::new();
        cmd_w.write_string("save-all");
        alice_f
            .write_packet(&mut alice_s, ids::PLAY_SB_CHAT_COMMAND, cmd_w.as_slice())
            .await
            .unwrap();
        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
        assert!(
            decode_system_chat(&body)
                .unwrap()
                .0
                .contains("Saved 0 dirty chunk")
        );

        // 6. /stop triggers graceful server shutdown
        let mut cmd_w = PacketWriter::new();
        cmd_w.write_string("stop");
        alice_f
            .write_packet(&mut alice_s, ids::PLAY_SB_CHAT_COMMAND, cmd_w.as_slice())
            .await
            .unwrap();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn end_to_end_event_bus_cancel_and_modify() {
        use crate::api::{BlockBreakEvent, Cancellable, PlayerChatEvent, PlayerJoinEvent};

        let cfg = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            view_distance: 0,
            online_mode: false,
            ..Default::default()
        };
        let mut server = ZCraftServer::bind(cfg).await.unwrap();
        let addr = server.local_addr();

        // Register Paper-style listeners
        server.events_mut().on::<PlayerJoinEvent, _>(|ev| {
            ev.join_message = Some(format!("Welcome, {}!", ev.name));
        });
        server.events_mut().on::<BlockBreakEvent, _>(|ev| {
            // Protect the floor at y = -49
            if ev.pos.y == -49 {
                ev.set_cancelled(true);
            }
        });
        server.events_mut().on::<PlayerChatEvent, _>(|ev| {
            ev.message = ev.message.replace("badword", "***");
        });

        let (tx, rx) = watch::channel(false);
        let server_task = tokio::spawn(async move { server.run(rx).await.unwrap() });

        let (mut alice_s, mut alice_f) = join_offline_player(addr, "Alice", 1).await;
        let (id, _) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE);

        // 1. Verify custom join_message from PlayerJoinEvent
        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
        assert_eq!(decode_system_chat(&body).unwrap().0, "Welcome, Alice!");

        // 2. Try breaking protected block (0, -49, 0) -> rolled back to stone (1) + BlockChangedAck
        let dig = ServerboundPlayerAction {
            action: ServerboundPlayerAction::START_DESTROY_BLOCK,
            pos: BlockPos::new(0, -49, 0),
            direction: Direction::Up,
            sequence: 42,
        };
        alice_f
            .write_packet(&mut alice_s, ids::PLAY_SB_PLAYER_ACTION, &dig.encode())
            .await
            .unwrap();

        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_BLOCK_UPDATE);
        let mut r = PacketReader::new(&body);
        assert_eq!(r.read_block_pos().unwrap(), BlockPos::new(0, -49, 0));
        assert_eq!(r.read_varint().unwrap(), 1); // rolled back to stone!

        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_BLOCK_CHANGED_ACK);
        assert_eq!(PacketReader::new(&body).read_varint().unwrap(), 42);

        // 3. Chat filter rewrites message
        let mut chat_w = PacketWriter::new();
        chat_w.write_string("hello badword");
        alice_f
            .write_packet(&mut alice_s, ids::PLAY_SB_CHAT, chat_w.as_slice())
            .await
            .unwrap();

        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
        assert_eq!(decode_system_chat(&body).unwrap().0, "<Alice> hello ***");

        let _ = tx.send(true);
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn end_to_end_inventory_creative_click_drop_and_pickup() {
        use crate::entity::{HOTBAR_START, ItemStack, click_type};
        use crate::protocol::packets::{ServerboundContainerClick, ServerboundSetCreativeModeSlot};

        let cfg = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            view_distance: 0,
            online_mode: false,
            ..Default::default()
        };
        let server = ZCraftServer::bind(cfg).await.unwrap();
        let addr = server.local_addr();
        let (tx, rx) = watch::channel(false);
        let server_task = tokio::spawn(async move { server.run(rx).await.unwrap() });

        let (mut alice_s, mut alice_f) = join_offline_player(addr, "Alice", 1).await;
        let (id, _) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE);

        // 1. Creative set slot 41 (hotbar slot 5) to 16x minecraft:dirt
        let dirt = ItemStack::from_name("minecraft:dirt", 16).unwrap();
        let creative_pkt = ServerboundSetCreativeModeSlot {
            slot: (HOTBAR_START + 5) as i16,
            stack: dirt.clone(),
        };
        alice_f
            .write_packet(
                &mut alice_s,
                ids::PLAY_SB_SET_CREATIVE_MODE_SLOT,
                &creative_pkt.encode(),
            )
            .await
            .unwrap();

        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_CONTAINER_SET_SLOT);
        let mut r = PacketReader::new(&body);
        assert_eq!(r.read_varint().unwrap(), 0); // container_id
        let _state_id = r.read_varint().unwrap();
        assert_eq!(r.read_i16().unwrap(), (HOTBAR_START + 5) as i16);
        assert_eq!(ItemStack::decode_network(&mut r).unwrap(), dirt);

        // 2. Container click: swap slot 41 with hotbar slot 6
        let click = ServerboundContainerClick {
            container_id: 0,
            state_id: 1,
            slot: (HOTBAR_START + 5) as i16,
            button: 6,
            mode: click_type::SWAP,
        };
        alice_f
            .write_packet(&mut alice_s, ids::PLAY_SB_CONTAINER_CLICK, &click.encode())
            .await
            .unwrap();
        let (id, _) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_CONTAINER_SET_CONTENT);

        // 3. Drop 1 item from selected hotbar slot 0 (stone: 64 -> 63) -> ContainerSetSlot + AddEntity(ItemEntity)
        let drop_pkt = ServerboundPlayerAction {
            action: ServerboundPlayerAction::DROP_ITEM,
            pos: BlockPos::ZERO,
            direction: Direction::Down,
            sequence: 0,
        };
        alice_f
            .write_packet(&mut alice_s, ids::PLAY_SB_PLAYER_ACTION, &drop_pkt.encode())
            .await
            .unwrap();

        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_CONTAINER_SET_SLOT);
        let mut r = PacketReader::new(&body);
        assert_eq!(r.read_varint().unwrap(), 0);
        let _state = r.read_varint().unwrap();
        assert_eq!(r.read_i16().unwrap(), HOTBAR_START as i16);
        let remaining = ItemStack::decode_network(&mut r).unwrap();
        assert_eq!(remaining.count, 63);

        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_ADD_ENTITY);
        let mut r = PacketReader::new(&body);
        let _item_entity_id = r.read_varint().unwrap();
        let _uuid = r.read_uuid().unwrap();
        // Verify spawned entity type is minecraft:item (72)
        assert_eq!(
            r.read_varint().unwrap(),
            crate::core::GameRegistries::global().item_entity_type_id() as i32
        );

        let _ = tx.send(true);
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn server_level_item_entity_proximity_pickup() {
        use crate::entity::ItemStack;
        use crate::server::level::SPAWN_POS;
        use tokio::sync::mpsc;

        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let metrics = Arc::new(TickMetrics::default());
        let next_id = Arc::new(AtomicI32::new(10));
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);

        let (mut level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();

        handle.send(LevelAction::PlayerJoin {
            entity_id: 1,
            uuid: Uuid::new_v4(),
            name: "Collector".to_owned(),
            properties: vec![],
            view_distance: 0,
            tx: out_tx,
        });
        level.tick().await;
        // Drain join PlayerInfoUpdate
        assert_eq!(
            out_rx.try_recv().unwrap().id,
            ids::PLAY_CB_PLAYER_INFO_UPDATE
        );

        // Spawn a 5x diamond drop right at player's feet with 0 pickup delay
        let diamonds = ItemStack::from_name("minecraft:diamond", 5).unwrap();
        let item_id = level.spawn_item_entity(diamonds.clone(), SPAWN_POS, 0);
        assert_eq!(out_rx.try_recv().unwrap().id, ids::PLAY_CB_ADD_ENTITY);

        // Next tick picks up the item entity
        level.tick().await;
        assert!(!level.entities.contains_key(&item_id));
        assert_eq!(
            out_rx.try_recv().unwrap().id,
            ids::PLAY_CB_CONTAINER_SET_CONTENT
        );
        assert_eq!(out_rx.try_recv().unwrap().id, ids::PLAY_CB_TAKE_ITEM_ENTITY);
        assert_eq!(out_rx.try_recv().unwrap().id, ids::PLAY_CB_REMOVE_ENTITIES);

        // Verify diamonds are now in player's inventory (hotbar slot 5, first empty slot)
        let player = level.entities.get(&1).unwrap().player.as_ref().unwrap();
        assert_eq!(
            *player.inventory.get(crate::entity::HOTBAR_START + 5),
            diamonds
        );
    }

    #[tokio::test]
    async fn server_level_fall_damage_melee_combat_death_and_respawn() {
        use crate::api::DamageKind;
        use crate::entity::GameMode;
        use crate::server::level::SPAWN_POS;
        use tokio::sync::mpsc;

        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let metrics = Arc::new(TickMetrics::default());
        let next_id = Arc::new(AtomicI32::new(10));
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);

        let (mut level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);
        let (alice_tx, mut alice_rx) = mpsc::unbounded_channel();
        let (bob_tx, mut bob_rx) = mpsc::unbounded_channel();

        handle.send(LevelAction::PlayerJoin {
            entity_id: 1,
            uuid: Uuid::new_v4(),
            name: "Alice".to_owned(),
            properties: vec![],
            view_distance: 0,
            tx: alice_tx,
        });
        handle.send(LevelAction::PlayerJoin {
            entity_id: 2,
            uuid: Uuid::new_v4(),
            name: "Bob".to_owned(),
            properties: vec![],
            view_distance: 0,
            tx: bob_tx,
        });
        level.tick().await;
        while alice_rx.try_recv().is_ok() {}
        while bob_rx.try_recv().is_ok() {}

        // Switch Bob to Survival so he can take damage
        level
            .entities
            .get_mut(&2)
            .unwrap()
            .player
            .as_mut()
            .unwrap()
            .game_mode = GameMode::Survival;

        // 1. Fall damage: Bob drops 7.0 blocks onto ground -> 4.0 HP damage (health 20 -> 16)
        handle.send(LevelAction::PlayerMove {
            entity_id: 2,
            position: Vec3::new(0.5, SPAWN_POS.y + 7.0, 0.5),
            yaw: None,
            pitch: None,
            on_ground: false,
        });
        handle.send(LevelAction::PlayerMove {
            entity_id: 2,
            position: SPAWN_POS,
            yaw: None,
            pitch: None,
            on_ground: true,
        });
        level.tick().await;
        assert_eq!(level.entities.get(&2).unwrap().living.unwrap().health, 16.0);
        let pkt = bob_rx.try_recv().unwrap();
        assert_eq!(pkt.id, ids::PLAY_CB_SET_HEALTH);

        // Immediate second hit during 10-tick invulnerability frames is ignored
        assert!(!level.hurt(2, Some(1), DamageKind::Melee, 1.0));
        for _ in 0..10 {
            level.tick().await;
        }
        while alice_rx.try_recv().is_ok() {}
        while bob_rx.try_recv().is_ok() {}

        // 2. Alice melee-attacks Bob -> health 16 -> 15 + SetEntityMotion knockback
        handle.send(LevelAction::PlayerAttack {
            attacker_id: 1,
            target_id: 2,
        });
        level.tick().await;
        assert_eq!(level.entities.get(&2).unwrap().living.unwrap().health, 15.0);
        assert_eq!(bob_rx.try_recv().unwrap().id, ids::PLAY_CB_SET_HEALTH);
        assert_eq!(
            bob_rx.try_recv().unwrap().id,
            ids::PLAY_CB_SET_ENTITY_MOTION
        );
        assert_eq!(
            alice_rx.try_recv().unwrap().id,
            ids::PLAY_CB_SET_ENTITY_MOTION
        );

        // 3. Lethal hit -> Bob dies and death message broadcasts
        for _ in 0..10 {
            level.tick().await;
        }
        assert!(level.hurt(2, Some(1), DamageKind::Generic, 20.0));
        assert!(level.entities.get(&2).unwrap().living.unwrap().dead);
        assert_eq!(bob_rx.try_recv().unwrap().id, ids::PLAY_CB_SET_HEALTH);
        let death_pkt = bob_rx.try_recv().unwrap();
        assert_eq!(death_pkt.id, ids::PLAY_CB_SYSTEM_CHAT);
        assert_eq!(decode_system_chat(&death_pkt.body).unwrap().0, "Bob died");

        // 4. Bob requests respawn -> Respawn + SetHealth(20) + PlayerPosition
        handle.send(LevelAction::PlayerRespawn { entity_id: 2 });
        level.tick().await;
        let living = level.entities.get(&2).unwrap().living.unwrap();
        assert!(!living.dead);
        assert_eq!(living.health, 20.0);
        assert_eq!(bob_rx.try_recv().unwrap().id, ids::PLAY_CB_RESPAWN);
        assert_eq!(bob_rx.try_recv().unwrap().id, ids::PLAY_CB_SET_HEALTH);
        assert_eq!(bob_rx.try_recv().unwrap().id, ids::PLAY_CB_PLAYER_POSITION);
    }

    #[tokio::test]
    async fn server_level_fluid_flow_redstone_and_block_entity_persistence() {
        use crate::core::GameRegistries;
        use crate::entity::ItemStack;
        use crate::world::BlockEntity;

        let unique = format!(
            "zcraft_be_{}_{}",
            std::process::id(),
            Uuid::new_v4().simple()
        );
        let dir = std::env::temp_dir().join(unique);
        let regs = GameRegistries::global();
        let water = regs.block_id("minecraft:water").unwrap();
        let chest = regs.block_id("minecraft:chest").unwrap();
        let rs_block = regs.block_id("minecraft:redstone_block").unwrap();
        let rs_wire = regs.block_id("minecraft:redstone_wire").unwrap();
        let rs_lamp = regs.block_id("minecraft:redstone_lamp").unwrap();

        let chest_pos = BlockPos::new(5, -48, 5);
        let diamonds = ItemStack::from_name("minecraft:diamond", 10).unwrap();

        {
            let chunks = Arc::new(
                ChunkManager::with_region_dir(dir.clone(), Arc::new(SuperflatGenerator::default()))
                    .unwrap(),
            );
            let metrics = Arc::new(TickMetrics::default());
            let next_id = Arc::new(AtomicI32::new(1));
            let (shutdown_tx, _) = watch::channel(false);
            let (mut level, _handle) =
                ServerLevel::new(Arc::clone(&chunks), metrics, next_id, shutdown_tx);

            // 1. Water flows down (5 ticks) then spreads horizontally (5 ticks)
            level.set_world_block(BlockPos::new(0, -47, 0), water).await;
            for _ in 0..5 {
                level.tick().await;
            }
            assert_eq!(level.get_world_block(BlockPos::new(0, -48, 0)).await, water);
            for _ in 0..5 {
                level.tick().await;
            }
            assert_eq!(level.get_world_block(BlockPos::new(1, -48, 0)).await, water);
            assert_eq!(
                level.get_world_block(BlockPos::new(-1, -48, 0)).await,
                water
            );

            // 2. Redstone circuit: source -> wire -> lamp
            level
                .set_world_block(BlockPos::new(10, -48, 0), rs_block)
                .await;
            level
                .set_world_block(BlockPos::new(11, -48, 0), rs_wire)
                .await;
            level
                .set_world_block(BlockPos::new(12, -48, 0), rs_lamp)
                .await;
            assert_eq!(level.redstone_power_at(BlockPos::new(11, -48, 0)).await, 15);
            assert_eq!(level.redstone_power_at(BlockPos::new(12, -48, 0)).await, 14);

            // 3. Chest block entity created automatically & persisted to .mca
            level.set_world_block(chest_pos, chest).await;
            let chunk_handle = chunks
                .get_or_load_chunk(chest_pos.chunk_pos())
                .await
                .unwrap();
            {
                let mut guard = chunk_handle.write().await;
                let mut be = BlockEntity::new_chest();
                if let BlockEntity::Chest { items } = &mut be {
                    items.insert(0, diamonds.clone());
                }
                guard.set_block_entity(chest_pos, be);
            }
            assert!(chunks.save_dirty_chunks().await.unwrap() >= 1);
            chunks.shutdown();
        }

        // Reopen from disk and verify chest block entity + items survived
        {
            let chunks =
                ChunkManager::with_region_dir(dir.clone(), Arc::new(SuperflatGenerator::default()))
                    .unwrap();
            let handle = chunks
                .get_or_load_chunk(chest_pos.chunk_pos())
                .await
                .unwrap();
            let guard = handle.read().await;
            let be = guard.block_entities().get(&chest_pos).unwrap();
            match be {
                BlockEntity::Chest { items } => assert_eq!(items.get(&0), Some(&diamonds)),
                other => panic!("expected chest block entity, got {other:?}"),
            }
            chunks.shutdown();
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn server_level_zombie_ai_chases_and_attacks_and_op_permissions_enforce() {
        use crate::entity::{GameMode, MobKind};
        use crate::server::level::SPAWN_POS;
        use tokio::sync::mpsc;

        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let metrics = Arc::new(TickMetrics::default());
        let next_id = Arc::new(AtomicI32::new(10));
        let (shutdown_tx, _) = watch::channel(false);

        let (mut level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);
        level.enforce_op = true;
        level.add_op("Admin");

        let (player_tx, mut player_rx) = mpsc::unbounded_channel();
        let (admin_tx, mut admin_rx) = mpsc::unbounded_channel();

        handle.send(LevelAction::PlayerJoin {
            entity_id: 1,
            uuid: Uuid::new_v4(),
            name: "Guest".to_owned(),
            properties: vec![],
            view_distance: 0,
            tx: player_tx,
        });
        handle.send(LevelAction::PlayerJoin {
            entity_id: 2,
            uuid: Uuid::new_v4(),
            name: "Admin".to_owned(),
            properties: vec![],
            view_distance: 0,
            tx: admin_tx,
        });
        level.tick().await;
        while player_rx.try_recv().is_ok() {}
        while admin_rx.try_recv().is_ok() {}

        // 1. OP permission enforcement: Guest cannot run /summon, Admin can
        handle.send(LevelAction::PlayerCommand {
            entity_id: 1,
            command: "summon zombie".to_owned(),
        });
        handle.send(LevelAction::PlayerCommand {
            entity_id: 2,
            command: "summon pig".to_owned(),
        });
        level.tick().await;

        let guest_reply = player_rx.try_recv().unwrap();
        assert_eq!(guest_reply.id, ids::PLAY_CB_SYSTEM_CHAT);
        assert!(
            decode_system_chat(&guest_reply.body)
                .unwrap()
                .0
                .contains("Insufficient permissions")
        );

        let mut admin_saw_pig = false;
        while let Ok(pkt) = admin_rx.try_recv() {
            if pkt.id == ids::PLAY_CB_ADD_ENTITY {
                admin_saw_pig = true;
            }
        }
        assert!(admin_saw_pig);

        // 2. Hostile Zombie spawns 3 blocks away from Survival Guest -> walks over & attacks
        level
            .entities
            .get_mut(&1)
            .unwrap()
            .player
            .as_mut()
            .unwrap()
            .game_mode = GameMode::Survival;

        let zombie_start = Vec3::new(SPAWN_POS.x + 3.0, SPAWN_POS.y, SPAWN_POS.z);
        let zombie_id = level.spawn_mob(MobKind::Zombie, zombie_start);
        assert_eq!(
            level.entities.get(&zombie_id).unwrap().entity_type_id,
            154 // exact MC 26.3 minecraft:zombie ID
        );

        for _ in 0..30 {
            level.tick().await;
        }

        let zombie_pos = level.entities.get(&zombie_id).unwrap().transform.position;
        assert!(zombie_pos.x < zombie_start.x);
        assert!(level.entities.get(&1).unwrap().living.unwrap().health < 20.0);
    }
}
