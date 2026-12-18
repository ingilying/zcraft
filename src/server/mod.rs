//! Async Minecraft server runtime (`net.minecraft.server`).

pub mod auth;
pub mod config;
pub mod connection;
pub mod tick;

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::core::{MC_VERSION, PROTOCOL_VERSION, TICKS_PER_SECOND, WORLD_VERSION};

pub use auth::{DEFAULT_SESSION_SERVER_URL, MojangAuthClient, VerifiedProfile};
pub use config::ServerConfig;
pub use connection::SharedServerState;
pub use tick::TickMetrics;

/// Top-level async ZCraft server instance.
pub struct ZCraftServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    shared: Arc<SharedServerState>,
    metrics: Arc<TickMetrics>,
}

impl ZCraftServer {
    pub async fn bind(config: ServerConfig) -> io::Result<Self> {
        let shared = SharedServerState::new(config.clone())
            .map_err(|e| io::Error::other(format!("failed to initialize server state: {e}")))?;
        let listener = TcpListener::bind(config.bind_addr).await?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            listener,
            local_addr,
            shared: Arc::new(shared),
            metrics: Arc::new(TickMetrics::default()),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn metrics(&self) -> Arc<TickMetrics> {
        Arc::clone(&self.metrics)
    }

    /// Runs the accept loop and 20 TPS tick loop until `shutdown` becomes `true`.
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) -> io::Result<()> {
        info!(
            addr = %self.local_addr,
            mc = MC_VERSION,
            protocol = PROTOCOL_VERSION,
            world_version = WORLD_VERSION,
            tps = TICKS_PER_SECOND,
            online_mode = self.shared.config.online_mode,
            "ZCraft server listening"
        );

        let tick_handle = tokio::spawn(tick::run_tick_loop(
            Arc::clone(&self.metrics),
            shutdown.clone(),
        ));

        loop {
            tokio::select! {
                accepted = self.listener.accept() => {
                    match accepted {
                        Ok((stream, peer)) => {
                            let shared = Arc::clone(&self.shared);
                            let conn_shutdown = shutdown.clone();
                            tokio::spawn(async move {
                                let _ = connection::handle_connection(stream, peer, shared, conn_shutdown).await;
                            });
                        }
                        Err(e) => {
                            warn!(error = %e, "failed to accept TCP connection");
                        }
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }

        let _ = tick_handle.await;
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
    use crate::core::{ChunkPos, Vec3};
    use crate::protocol::packets::{
        ClientIntent, ClientIntentionPacket, ClientboundHelloPacket, KnownPack,
        ServerStatusPayload, ServerboundHelloPacket, ServerboundKeyPacket,
        ServerboundMovePlayerPos, encode_select_known_packs, ids,
    };
    use crate::protocol::{PacketFramer, PacketReader, minecraft_server_hash};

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
}
