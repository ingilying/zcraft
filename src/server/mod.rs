//! Async Minecraft server runtime (`net.minecraft.server`).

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
        let listener = TcpListener::bind(config.bind_addr).await?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            listener,
            local_addr,
            shared: Arc::new(SharedServerState::new(config)),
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
        info!("ZCraft server stopped");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;
    use uuid::Uuid;

    use crate::protocol::packets::{
        ClientIntent, ClientIntentionPacket, KnownPack, ServerStatusPayload,
        ServerboundHelloPacket, encode_select_known_packs, ids,
    };
    use crate::protocol::{PacketFramer, PacketReader};

    #[tokio::test]
    async fn end_to_end_status_ping_and_play_join() {
        let cfg = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            view_distance: 1,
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
        }

        // Verify tick loop advanced
        assert!(metrics.ticks() >= 1);

        let _ = tx.send(true);
        server_task.await.unwrap();
    }
}
