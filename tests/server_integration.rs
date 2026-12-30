//! End-to-end TCP and ServerLevel integration tests.

#[path = "support/teleport.rs"]
mod teleport;

use rsa::pkcs8::DecodePublicKey;
use rsa::{Pkcs1v15Encrypt, RsaPublicKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uuid::Uuid;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicI32;
use tokio::net::TcpListener;
use tokio::sync::watch;
use zcraft::core::{BlockPos, ChunkPos, Direction, Vec3};
use zcraft::core::{MC_VERSION, PROTOCOL_VERSION};
use zcraft::protocol::packets::{
    ClientIntent, ClientIntentionPacket, ClientboundHelloPacket, KnownPack, ServerStatusPayload,
    ServerboundHelloPacket, ServerboundKeyPacket, ServerboundMovePlayerPos,
    ServerboundPlayerAction, ServerboundUseItemOn, decode_system_chat, encode_select_known_packs,
    ids,
};
use zcraft::protocol::{PacketFramer, PacketReader, PacketWriter, minecraft_server_hash};
use zcraft::server::*;
use zcraft::world::{ChunkManager, SuperflatGenerator};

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

        // Configuration: Brand + UpdateEnabledFeatures + SelectKnownPacks
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::CONFIG_CB_CUSTOM_PAYLOAD);
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::CONFIG_CB_UPDATE_ENABLED_FEATURES);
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

        // Expect all synchronized RegistryData packets, then UpdateTags, then FinishConfiguration
        let mut registry_count = 0usize;
        loop {
            let (id, _) = framer.read_packet(&mut stream).await.unwrap();
            match id {
                ids::CONFIG_CB_REGISTRY_DATA => registry_count += 1,
                ids::CONFIG_CB_UPDATE_TAGS => {}
                ids::CONFIG_CB_FINISH => break,
                other => panic!("unexpected config packet id {other}"),
            }
        }
        assert_eq!(
            registry_count,
            zcraft::core::GameRegistries::global()
                .synchronized_registries()
                .len()
        );
        framer
            .write_packet(&mut stream, ids::CONFIG_SB_FINISH, &[])
            .await
            .unwrap();

        // Play: Login, SetDefaultSpawnPosition, PlayerPosition, GameEvent(13), SetChunkCacheCenter, ChunkBatchStart, 9 chunks, ChunkBatchFinished
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_LOGIN);
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_PLAYER_ABILITIES);
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SET_DEFAULT_SPAWN_POSITION);
        let (id, body) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_PLAYER_POSITION);
        framer
            .write_packet(
                &mut stream,
                ids::PLAY_SB_ACCEPT_TELEPORTATION,
                &teleport::acknowledge(&body),
            )
            .await
            .unwrap();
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
        // Expect self PlayerInfoUpdate + Commands + ContainerSetContent + SetTime
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE);
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_COMMANDS);
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_CONTAINER_SET_CONTENT);
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SET_TIME);
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SET_ENTITY_DATA);
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SET_HELD_SLOT);
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SET_EQUIPMENT);
        let (id, body) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
        assert_eq!(
            decode_system_chat(&body).unwrap().0,
            "Steve joined the game"
        );

        // Move player into chunk (1, 0): expect 3 ForgetLevelChunk (x=-1) BEFORE
        // SetChunkCacheCenter(1, 0) (matching Paper RegionizedPlayerChunkLoader so the client
        // does not drop out-of-range unloads), followed by ChunkBatchStart, 3 LevelChunkWithLight
        // (x=2), ChunkBatchFinished.
        let approach = ServerboundMovePlayerPos {
            position: Vec3::new(10.5, -48., 0.5),
            flags: 1,
        };
        framer
            .write_packet(
                &mut stream,
                ids::PLAY_SB_MOVE_PLAYER_POS,
                &approach.encode(),
            )
            .await
            .unwrap();
        framer
            .write_packet(&mut stream, ids::PLAY_SB_CLIENT_TICK_END, &[])
            .await
            .unwrap();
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

        for _ in 0..3 {
            let (id, body) = read_next_non_periodic(&mut stream, &mut framer).await;
            assert_eq!(id, ids::PLAY_CB_FORGET_LEVEL_CHUNK);
            let pos = ChunkPos::from_long(PacketReader::new(&body).read_i64().unwrap());
            assert_eq!(pos.x, -1);
        }

        let (id, body) = read_next_non_periodic(&mut stream, &mut framer).await;
        assert_eq!(id, ids::PLAY_CB_SET_CHUNK_CACHE_CENTER);
        let mut r = PacketReader::new(&body);
        assert_eq!(r.read_varint().unwrap(), 1);
        assert_eq!(r.read_varint().unwrap(), 0);

        let (id, _) = read_next_non_periodic(&mut stream, &mut framer).await;
        assert_eq!(id, ids::PLAY_CB_CHUNK_BATCH_START);
        for _ in 0..3 {
            let (id, body) = read_next_non_periodic(&mut stream, &mut framer).await;
            assert_eq!(id, ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT);
            let mut r = PacketReader::new(&body);
            assert_eq!(r.read_i32().unwrap(), 2);
        }
        let (id, _) = read_next_non_periodic(&mut stream, &mut framer).await;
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
    assert_eq!(id, ids::CONFIG_CB_UPDATE_ENABLED_FEATURES);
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

    loop {
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        if id == ids::CONFIG_CB_FINISH {
            break;
        }
    }
    framer
        .write_packet(&mut stream, ids::CONFIG_SB_FINISH, &[])
        .await
        .unwrap();

    // Drain initial Play state up through ChunkBatchFinished
    for expected_id in [
        ids::PLAY_CB_LOGIN,
        ids::PLAY_CB_PLAYER_ABILITIES,
        ids::PLAY_CB_SET_DEFAULT_SPAWN_POSITION,
        ids::PLAY_CB_PLAYER_POSITION,
        ids::PLAY_CB_GAME_EVENT,
        ids::PLAY_CB_SET_CHUNK_CACHE_CENTER,
        ids::PLAY_CB_CHUNK_BATCH_START,
    ] {
        let (id, body) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, expected_id);
        if id == ids::PLAY_CB_PLAYER_POSITION {
            framer
                .write_packet(
                    &mut stream,
                    ids::PLAY_SB_ACCEPT_TELEPORTATION,
                    &teleport::acknowledge(&body),
                )
                .await
                .unwrap();
        }
    }
    for _ in 0..expected_chunks {
        let (id, _) = framer.read_packet(&mut stream).await.unwrap();
        assert_eq!(id, ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT);
    }
    let (id, _) = framer.read_packet(&mut stream).await.unwrap();
    assert_eq!(id, ids::PLAY_CB_CHUNK_BATCH_FINISHED);

    (stream, framer)
}

fn is_phase5_additive(id: i32) -> bool {
    matches!(
        id,
        ids::PLAY_CB_PLAYER_ABILITIES
            | ids::PLAY_CB_SET_ENTITY_DATA
            | ids::PLAY_CB_SET_HELD_SLOT
            | ids::PLAY_CB_SET_EQUIPMENT
            | ids::PLAY_CB_HURT_ANIMATION
            | ids::PLAY_CB_DAMAGE_EVENT
            | ids::PLAY_CB_SOUND
            | ids::PLAY_CB_LEVEL_EVENT
            | ids::PLAY_CB_SWING_ANIMATION
            | ids::PLAY_CB_ENTITY_EVENT
            | ids::PLAY_CB_BLOCK_ENTITY_DATA
            | ids::PLAY_CB_BLOCK_EVENT
            | ids::PLAY_CB_LIGHT_UPDATE
            | ids::PLAY_CB_BOSS_EVENT
            | ids::PLAY_CB_ADD_ENTITY
            | ids::PLAY_CB_ENTITY_POSITION_SYNC
            | ids::PLAY_CB_BUNDLE_DELIMITER
            | ids::PLAY_CB_ROTATE_HEAD
            | ids::PLAY_CB_MOVE_ENTITY_POS
            | ids::PLAY_CB_MOVE_ENTITY_POS_ROT
            | ids::PLAY_CB_MOVE_ENTITY_ROT
            | ids::PLAY_CB_UPDATE_ATTRIBUTES
            | ids::PLAY_CB_SET_TIME
            | ids::PLAY_CB_CHUNK_BATCH_START
            | ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT
            | ids::PLAY_CB_CHUNK_BATCH_FINISHED
            | ids::PLAY_CB_SET_CHUNK_CACHE_CENTER
            | ids::PLAY_CB_FORGET_LEVEL_CHUNK
            | ids::PLAY_CB_BLOCK_UPDATE
    )
}

/// Reads the next packet, skipping periodic time/keep-alive broadcasts that can
/// interleave with movement-triggered chunk updates depending on tick timing.
async fn read_next_non_periodic(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
) -> (i32, Vec<u8>) {
    loop {
        let (id, body) = framer.read_packet(stream).await.unwrap();
        if id != ids::PLAY_CB_SET_TIME && id != ids::PLAY_CB_KEEP_ALIVE {
            return (id, body);
        }
    }
}

async fn read_expected(
    stream: &mut TcpStream,
    framer: &mut PacketFramer,
    expected: i32,
) -> (i32, Vec<u8>) {
    loop {
        let (id, body) = framer.read_packet(stream).await.unwrap();
        if id == expected {
            return (id, body);
        }
        assert!(
            is_phase5_additive(id),
            "unexpected packet {id}, expected {expected}"
        );
    }
}

fn recv_expected(
    rx: &mut zcraft::server::level::OutboundReceiver,
    expected: i32,
) -> zcraft::server::level::OutboundPacket {
    loop {
        let pkt = rx.try_recv().expect("expected packet missing");
        if pkt.id == expected {
            return pkt;
        }
        assert!(
            is_phase5_additive(pkt.id),
            "unexpected packet {}, expected {expected}",
            pkt.id
        );
    }
}

async fn drain_join_init_packets(stream: &mut TcpStream, framer: &mut PacketFramer) -> String {
    for expected in [
        ids::PLAY_CB_COMMANDS,
        ids::PLAY_CB_CONTAINER_SET_CONTENT,
        ids::PLAY_CB_SET_TIME,
    ] {
        let _ = read_expected(stream, framer, expected).await;
    }
    let (id, body) = read_expected(stream, framer, ids::PLAY_CB_SYSTEM_CHAT).await;
    assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
    decode_system_chat(&body).unwrap().0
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
    drain_join_init_packets(&mut alice_s, &mut alice_f).await;

    // 2. Bob joins -> Bob sees self + Alice, Alice sees Bob
    let (mut bob_s, mut bob_f) = join_offline_player(addr, "Bob", 1).await;
    let (id, _) = bob_f.read_packet(&mut bob_s).await.unwrap();
    assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE); // Bob self
    let (id, _) = bob_f.read_packet(&mut bob_s).await.unwrap();
    assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE); // Alice info
    let (id, _) = read_expected(&mut bob_s, &mut bob_f, ids::PLAY_CB_ADD_ENTITY).await;
    assert_eq!(id, ids::PLAY_CB_ADD_ENTITY); // Alice entity (bundled)
    let bob_join = drain_join_init_packets(&mut bob_s, &mut bob_f).await;
    assert_eq!(bob_join, "Bob joined the game");

    let (id, _) = read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_PLAYER_INFO_UPDATE).await;
    assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE); // Bob info
    let (id, _) = read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_ADD_ENTITY).await;
    assert_eq!(id, ids::PLAY_CB_ADD_ENTITY); // Bob entity
    let (id, body) = read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_SYSTEM_CHAT).await;
    assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
    assert_eq!(decode_system_chat(&body).unwrap().0, "Bob joined the game");

    // 3. Alice moves within chunk (0, 0) -> Bob receives compact MC 26.3 MoveEntityPos (54)
    let mv = ServerboundMovePlayerPos {
        position: Vec3::new(3.5, -48.0, 2.5),
        flags: 1,
    };
    alice_f
        .write_packet(&mut alice_s, ids::PLAY_SB_MOVE_PLAYER_POS, &mv.encode())
        .await
        .unwrap();
    let (id, _) = read_expected(&mut bob_s, &mut bob_f, ids::PLAY_CB_MOVE_ENTITY_POS).await;
    assert_eq!(id, ids::PLAY_CB_MOVE_ENTITY_POS);

    // 4. Alice selects hotbar slot 1 (grass_block = 9) and places on top of (2, -49, 0) -> (2, -48, 0)
    //    (Bob is standing at (0.5, -48.0, 0.5), so (2, -48, 0) is unobstructed.)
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
        pos: BlockPos::new(2, -49, 0),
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

    // Alice receives BlockUpdate((2, -48, 0), grass_id) + BlockChangedAck(7)
    let grass_id = zcraft::core::GameRegistries::global()
        .block_state_id("minecraft:grass_block")
        .unwrap() as i32;
    let (id, body) = read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_BLOCK_UPDATE).await;
    assert_eq!(id, ids::PLAY_CB_BLOCK_UPDATE);
    let mut r = PacketReader::new(&body);
    assert_eq!(r.read_block_pos().unwrap(), BlockPos::new(2, -48, 0));
    assert_eq!(r.read_varint().unwrap(), grass_id);
    let (id, body) =
        read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_BLOCK_CHANGED_ACK).await;
    assert_eq!(id, ids::PLAY_CB_BLOCK_CHANGED_ACK);
    assert_eq!(PacketReader::new(&body).read_varint().unwrap(), 7);

    // Bob also receives BlockUpdate((2, -48, 0), grass_id)
    let (id, body) = read_expected(&mut bob_s, &mut bob_f, ids::PLAY_CB_BLOCK_UPDATE).await;
    assert_eq!(id, ids::PLAY_CB_BLOCK_UPDATE);
    let mut r = PacketReader::new(&body);
    assert_eq!(r.read_block_pos().unwrap(), BlockPos::new(2, -48, 0));
    assert_eq!(r.read_varint().unwrap(), grass_id);

    // 5. Bob breaks (2, -48, 0) -> both receive BlockUpdate(..., 0), Bob also receives BlockChangedAck(8)
    let dig = ServerboundPlayerAction {
        action: ServerboundPlayerAction::START_DESTROY_BLOCK,
        pos: BlockPos::new(2, -48, 0),
        direction: Direction::Up,
        sequence: 8,
    };
    bob_f
        .write_packet(&mut bob_s, ids::PLAY_SB_PLAYER_ACTION, &dig.encode())
        .await
        .unwrap();

    let (id, body) = read_expected(&mut bob_s, &mut bob_f, ids::PLAY_CB_BLOCK_UPDATE).await;
    assert_eq!(id, ids::PLAY_CB_BLOCK_UPDATE);
    let mut r = PacketReader::new(&body);
    assert_eq!(r.read_block_pos().unwrap(), BlockPos::new(2, -48, 0));
    assert_eq!(r.read_varint().unwrap(), 0);
    let (id, body) = read_expected(&mut bob_s, &mut bob_f, ids::PLAY_CB_BLOCK_CHANGED_ACK).await;
    assert_eq!(id, ids::PLAY_CB_BLOCK_CHANGED_ACK);
    assert_eq!(PacketReader::new(&body).read_varint().unwrap(), 8);

    let (id, body) = read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_BLOCK_UPDATE).await;
    assert_eq!(id, ids::PLAY_CB_BLOCK_UPDATE);
    let mut r = PacketReader::new(&body);
    assert_eq!(r.read_block_pos().unwrap(), BlockPos::new(2, -48, 0));
    assert_eq!(r.read_varint().unwrap(), 0);

    // 6. Alice disconnects -> Bob receives RemoveEntities + PlayerInfoRemove
    drop(alice_s);
    let (id, _) = read_expected(&mut bob_s, &mut bob_f, ids::PLAY_CB_REMOVE_ENTITIES).await;
    assert_eq!(id, ids::PLAY_CB_REMOVE_ENTITIES);
    let (id, _) = read_expected(&mut bob_s, &mut bob_f, ids::PLAY_CB_PLAYER_INFO_REMOVE).await;
    assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_REMOVE);
    let (id, body) = read_expected(&mut bob_s, &mut bob_f, ids::PLAY_CB_SYSTEM_CHAT).await;
    assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
    assert_eq!(decode_system_chat(&body).unwrap().0, "Alice left the game");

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
    drain_join_init_packets(&mut alice_s, &mut alice_f).await;

    let (mut bob_s, mut bob_f) = join_offline_player(addr, "Bob", 1).await;
    for _ in 0..3 {
        let _ = bob_f.read_packet(&mut bob_s).await.unwrap(); // self info, Alice info, Alice entity
    }
    let bob_join = drain_join_init_packets(&mut bob_s, &mut bob_f).await;
    assert_eq!(bob_join, "Bob joined the game");
    let (id, _) = read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_PLAYER_INFO_UPDATE).await;
    assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE); // Bob info
    let (id, _) = read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_ADD_ENTITY).await;
    assert_eq!(id, ids::PLAY_CB_ADD_ENTITY); // Bob entity
    let (id, body) = read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_SYSTEM_CHAT).await;
    assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
    assert_eq!(decode_system_chat(&body).unwrap().0, "Bob joined the game");

    // 1. Alice sends chat message -> both Alice and Bob receive SystemChat("<Alice> hello")
    let mut chat_w = PacketWriter::new();
    chat_w.write_string("hello");
    alice_f
        .write_packet(&mut alice_s, ids::PLAY_SB_CHAT, chat_w.as_slice())
        .await
        .unwrap();

    let (id, body) = read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_SYSTEM_CHAT).await;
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
    let tps_msg = decode_system_chat(&body).unwrap().0;
    assert!(
        tps_msg.starts_with("TPS: 20.0"),
        "unexpected /tps reply: {tps_msg}"
    );

    // 3. /gamemode survival -> GameEvent(3, 0.0) + PlayerInfoUpdate(UPDATE_GAME_MODE) + SystemChat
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
    assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE);
    assert_eq!(body[0], 0x04); // UPDATE_GAME_MODE
    let (id, body) = read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_SYSTEM_CHAT).await;
    assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
    assert!(decode_system_chat(&body).unwrap().0.contains("Survival"));
    let (id, body) = bob_f.read_packet(&mut bob_s).await.unwrap();
    assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE);
    assert_eq!(body[0], 0x04); // Bob also receives Alice's UPDATE_GAME_MODE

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
    use zcraft::api::{BlockBreakEvent, Cancellable, PlayerChatEvent, PlayerJoinEvent};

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
    let join_msg = drain_join_init_packets(&mut alice_s, &mut alice_f).await;

    // 1. Verify custom join_message from PlayerJoinEvent
    assert_eq!(join_msg, "Welcome, Alice!");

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

    let (id, body) =
        read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_BLOCK_CHANGED_ACK).await;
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
    use zcraft::entity::{HOTBAR_START, ItemStack, click_type};
    use zcraft::protocol::packets::{ServerboundContainerClick, ServerboundSetCreativeModeSlot};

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
    drain_join_init_packets(&mut alice_s, &mut alice_f).await;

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

    let (id, body) =
        read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_CONTAINER_SET_SLOT).await;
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
        changed_slots: Vec::new(),
        carried_item: None,
    };
    alice_f
        .write_packet(&mut alice_s, ids::PLAY_SB_CONTAINER_CLICK, &click.encode())
        .await
        .unwrap();
    let (id, _) = read_expected(
        &mut alice_s,
        &mut alice_f,
        ids::PLAY_CB_CONTAINER_SET_CONTENT,
    )
    .await;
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

    let (id, body) =
        read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_CONTAINER_SET_SLOT).await;
    assert_eq!(id, ids::PLAY_CB_CONTAINER_SET_SLOT);
    let mut r = PacketReader::new(&body);
    assert_eq!(r.read_varint().unwrap(), 0);
    let _state = r.read_varint().unwrap();
    assert_eq!(r.read_i16().unwrap(), HOTBAR_START as i16);
    let remaining = ItemStack::decode_network(&mut r).unwrap();
    assert_eq!(remaining.count, 63);

    // Entity pairing packets are wrapped in a bundle (vanilla `ServerEntity::sendPairingData`).
    let (mut id, mut body) = alice_f.read_packet(&mut alice_s).await.unwrap();
    if id == ids::PLAY_CB_BUNDLE_DELIMITER {
        (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
    }
    assert_eq!(id, ids::PLAY_CB_ADD_ENTITY);
    let mut r = PacketReader::new(&body);
    let _item_entity_id = r.read_varint().unwrap();
    let _uuid = r.read_uuid().unwrap();
    // Verify spawned entity type is minecraft:item (72)
    assert_eq!(
        r.read_varint().unwrap(),
        zcraft::core::GameRegistries::global().item_entity_type_id() as i32
    );

    let _ = tx.send(true);
    server_task.await.unwrap();
}

#[tokio::test]
async fn server_level_item_entity_proximity_pickup() {
    use zcraft::entity::ItemStack;
    use zcraft::server::level::{SPAWN_POS, outbound_channel};

    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let metrics = Arc::new(TickMetrics::default());
    let next_id = Arc::new(AtomicI32::new(10));
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);

    let (mut level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);
    let (out_tx, mut out_rx) = outbound_channel();

    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::new_v4(),
        name: "Collector".to_owned(),
        properties: vec![],
        view_distance: 0,
        tx: out_tx,
    });
    level.tick().await;
    // Drain join packets (PlayerInfoUpdate, Commands, ContainerSetContent, SetTime)
    assert_eq!(
        out_rx.try_recv().unwrap().id,
        ids::PLAY_CB_PLAYER_INFO_UPDATE
    );
    assert_eq!(out_rx.try_recv().unwrap().id, ids::PLAY_CB_COMMANDS);
    assert_eq!(
        out_rx.try_recv().unwrap().id,
        ids::PLAY_CB_CONTAINER_SET_CONTENT
    );
    assert_eq!(out_rx.try_recv().unwrap().id, ids::PLAY_CB_SET_TIME);
    assert_eq!(out_rx.try_recv().unwrap().id, ids::PLAY_CB_SET_ENTITY_DATA);
    let selected = out_rx.try_recv().unwrap();
    assert_eq!(selected.id, ids::PLAY_CB_SET_HELD_SLOT);
    assert_eq!(selected.body.as_ref(), &[0]);
    assert_eq!(out_rx.try_recv().unwrap().id, ids::PLAY_CB_SET_EQUIPMENT);
    let join_chat = out_rx.try_recv().unwrap();
    assert_eq!(join_chat.id, ids::PLAY_CB_SYSTEM_CHAT);
    assert_eq!(
        decode_system_chat(&join_chat.body).unwrap().0,
        "Collector joined the game"
    );

    // Spawn a 5x diamond drop right at player's feet with 0 pickup delay
    let diamonds = ItemStack::from_name("minecraft:diamond", 5).unwrap();
    let item_id = level
        .spawn_item_entity(diamonds.clone(), SPAWN_POS, 0)
        .unwrap();
    assert_eq!(
        recv_expected(&mut out_rx, ids::PLAY_CB_ADD_ENTITY).id,
        ids::PLAY_CB_ADD_ENTITY
    );

    // Next tick picks up the item entity
    level.tick().await;
    assert!(!level.has_entity(item_id));
    assert_eq!(
        recv_expected(&mut out_rx, ids::PLAY_CB_CONTAINER_SET_CONTENT).id,
        ids::PLAY_CB_CONTAINER_SET_CONTENT
    );
    assert_eq!(
        recv_expected(&mut out_rx, ids::PLAY_CB_TAKE_ITEM_ENTITY).id,
        ids::PLAY_CB_TAKE_ITEM_ENTITY
    );
    assert_eq!(
        recv_expected(&mut out_rx, ids::PLAY_CB_REMOVE_ENTITIES).id,
        ids::PLAY_CB_REMOVE_ENTITIES
    );

    // Verify diamonds are now in player's inventory (hotbar slot 5, first empty slot)
    let slot_item = level
        .with_player(1, |p| {
            p.inventory.get(zcraft::entity::HOTBAR_START + 5).clone()
        })
        .unwrap();
    assert_eq!(slot_item, diamonds);
}

#[tokio::test]
async fn server_level_fall_damage_melee_combat_death_and_respawn() {
    use zcraft::api::DamageKind;
    use zcraft::entity::GameMode;
    use zcraft::server::level::{SPAWN_POS, outbound_channel};

    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let metrics = Arc::new(TickMetrics::default());
    let next_id = Arc::new(AtomicI32::new(10));
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);

    let (mut level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);
    let (alice_tx, mut alice_rx) = outbound_channel();
    let (bob_tx, mut bob_rx) = outbound_channel();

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
        .with_player_mut(2, |p| p.game_mode = GameMode::Survival)
        .unwrap();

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
    assert_eq!(level.entity_health(2), Some(16.0));
    let _pkt = recv_expected(&mut bob_rx, ids::PLAY_CB_SET_HEALTH);

    // Immediate second hit during 10-tick invulnerability frames is ignored
    assert!(!level.hurt(2, Some(1), DamageKind::Melee, 1.0));
    level.with_living_mut(2, |living| living.food = 12);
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
    assert_eq!(level.entity_health(2), Some(15.0));
    assert_eq!(
        recv_expected(&mut bob_rx, ids::PLAY_CB_SET_HEALTH).id,
        ids::PLAY_CB_SET_HEALTH
    );
    assert_eq!(
        recv_expected(&mut bob_rx, ids::PLAY_CB_SET_ENTITY_MOTION).id,
        ids::PLAY_CB_SET_ENTITY_MOTION
    );
    assert_eq!(
        recv_expected(&mut alice_rx, ids::PLAY_CB_SET_ENTITY_MOTION).id,
        ids::PLAY_CB_SET_ENTITY_MOTION
    );

    // 3. Lethal hit -> Bob dies and death message broadcasts
    for _ in 0..10 {
        level.tick().await;
    }
    assert!(level.hurt(2, Some(1), DamageKind::Generic, 20.0));
    assert!(level.entity_living(2).unwrap().dead);
    let _ = recv_expected(&mut bob_rx, ids::PLAY_CB_SET_HEALTH);
    let death_pkt = recv_expected(&mut bob_rx, ids::PLAY_CB_SYSTEM_CHAT);
    assert_eq!(decode_system_chat(&death_pkt.body).unwrap().0, "Bob died");
    // ClientboundPlayerCombatKillPacket opens the client death screen.
    let kill_pkt = recv_expected(&mut bob_rx, ids::PLAY_CB_PLAYER_COMBAT_KILL);
    assert_eq!(kill_pkt.id, ids::PLAY_CB_PLAYER_COMBAT_KILL);

    // 4. Bob requests respawn -> Respawn + SetHealth(20) + own metadata/equipment + PlayerPosition
    handle.send(LevelAction::PlayerRespawn { entity_id: 2 });
    level.tick().await;
    let living = level.entity_living(2).unwrap();
    assert!(!living.dead);
    assert_eq!(living.health, 20.0);
    assert_eq!(
        recv_expected(&mut bob_rx, ids::PLAY_CB_RESPAWN).id,
        ids::PLAY_CB_RESPAWN
    );
    assert_eq!(
        recv_expected(&mut bob_rx, ids::PLAY_CB_SET_DEFAULT_SPAWN_POSITION).id,
        ids::PLAY_CB_SET_DEFAULT_SPAWN_POSITION
    );
    assert_eq!(
        recv_expected(&mut bob_rx, ids::PLAY_CB_GAME_EVENT).id,
        ids::PLAY_CB_GAME_EVENT
    );
    assert_eq!(
        recv_expected(&mut bob_rx, ids::PLAY_CB_SET_CHUNK_CACHE_CENTER).id,
        ids::PLAY_CB_SET_CHUNK_CACHE_CENTER
    );
    assert_eq!(
        recv_expected(&mut bob_rx, ids::PLAY_CB_SET_TIME).id,
        ids::PLAY_CB_SET_TIME
    );
    assert_eq!(
        recv_expected(&mut bob_rx, ids::PLAY_CB_SET_HEALTH).id,
        ids::PLAY_CB_SET_HEALTH
    );
    assert_eq!(
        recv_expected(&mut bob_rx, ids::PLAY_CB_SET_ENTITY_DATA).id,
        ids::PLAY_CB_SET_ENTITY_DATA
    );
    assert_eq!(
        recv_expected(&mut bob_rx, ids::PLAY_CB_SET_HELD_SLOT)
            .body
            .as_ref(),
        &[0]
    );
    assert_eq!(
        recv_expected(&mut bob_rx, ids::PLAY_CB_SET_EQUIPMENT).id,
        ids::PLAY_CB_SET_EQUIPMENT
    );
    assert_eq!(
        recv_expected(&mut bob_rx, ids::PLAY_CB_PLAYER_POSITION).id,
        ids::PLAY_CB_PLAYER_POSITION
    );
}

#[tokio::test]
async fn server_level_fluid_flow_redstone_and_block_entity_persistence() {
    use zcraft::core::GameRegistries;
    use zcraft::entity::ItemStack;
    use zcraft::world::BlockEntity;

    let unique = format!(
        "zcraft_be_{}_{}",
        std::process::id(),
        Uuid::new_v4().simple()
    );
    let dir = std::env::temp_dir().join(unique);
    let regs = GameRegistries::global();
    let water = regs.block_state_id("minecraft:water").unwrap();
    let chest = regs.block_state_id("minecraft:chest").unwrap();
    let rs_block = regs.block_state_id("minecraft:redstone_block").unwrap();
    let rs_wire = regs.block_state_id("minecraft:redstone_wire").unwrap();
    let rs_lamp = regs.block_state_id("minecraft:redstone_lamp").unwrap();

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
        let falling_water = zcraft::core::BlockStateTable::global()
            .state_id("minecraft:water", &[("level".to_owned(), "8".to_owned())])
            .unwrap();
        assert_eq!(
            level.get_world_block(BlockPos::new(0, -48, 0)).await,
            falling_water
        );
        for _ in 0..5 {
            level.tick().await;
        }
        let is_water =
            |state: u32| regs.block_name_from_state(state).as_deref() == Some("minecraft:water");
        assert!(is_water(
            level.get_world_block(BlockPos::new(1, -48, 0)).await
        ));
        assert!(is_water(
            level.get_world_block(BlockPos::new(-1, -48, 0)).await
        ));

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
            let mut guard = chunk_handle.write().unwrap();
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
        let guard = handle.read().unwrap();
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
    use zcraft::entity::{GameMode, MobKind};
    use zcraft::server::level::{SPAWN_POS, outbound_channel};

    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let metrics = Arc::new(TickMetrics::default());
    let next_id = Arc::new(AtomicI32::new(10));
    let (shutdown_tx, _) = watch::channel(false);

    let (mut level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);
    level.enforce_op = true;
    level.add_op("Admin");

    let (player_tx, mut player_rx) = outbound_channel();
    let (admin_tx, mut admin_rx) = outbound_channel();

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
        .chunks
        .get_or_load_chunk(ChunkPos::ZERO)
        .await
        .unwrap();
    level
        .with_player_mut(1, |p| p.game_mode = GameMode::Survival)
        .unwrap();

    // Keep the guest as the only attackable player and exclude daylight fire.
    level
        .with_player_mut(2, |p| p.game_mode = GameMode::Creative)
        .unwrap();
    level.day_time = 18_000;
    let zombie_start = Vec3::new(SPAWN_POS.x + 3.0, SPAWN_POS.y, SPAWN_POS.z);
    let zombie_id = level.spawn_mob(MobKind::Zombie, zombie_start).unwrap();
    assert_eq!(
        level.entity_type_id(zombie_id),
        Some(154) // exact MC 26.3 minecraft:zombie ID
    );

    // Acquisition is randomized. Measure the chase from the first successful scan.
    for _ in 0..300 {
        if level.mob_target(zombie_id) == Some(Some(1)) {
            break;
        }
        level.tick().await;
    }
    assert_eq!(level.mob_target(zombie_id), Some(Some(1)));
    for _ in 0..30 {
        level.tick().await;
    }

    let zombie_pos = level.entity_position(zombie_id).unwrap();
    assert!(zombie_pos.x < zombie_start.x);
    assert!(level.entity_health(1).unwrap() < 20.0);
}

#[tokio::test]
async fn end_to_end_zcraft_toml_and_level_dat_restart_persistence() {
    use zcraft::server::{GeneratorKind, ZCraftConfig};
    use zcraft::world::LevelData;

    let base_dir = std::env::temp_dir().join(format!("zcraft_4_1_{}", Uuid::new_v4().simple()));
    let world_dir = base_dir.join("my_world");
    let cfg_path = base_dir.join("zcraft.toml");

    let mut layered = ZCraftConfig::default();
    layered.server.bind_addr = "127.0.0.1:0".parse().unwrap();
    layered.server.online_mode = false;
    layered.server.world_dir = Some(world_dir.clone());
    layered.server.auto_download_vanilla_data = false;
    layered.world_defaults.generator = GeneratorKind::Void;
    layered.world_defaults.seed = Some(424_242);
    layered.world_defaults.view_distance = 1;

    std::fs::create_dir_all(&base_dir).unwrap();
    std::fs::write(&cfg_path, layered.to_toml_string().unwrap()).unwrap();

    // First run: server boots from zcraft.toml, ticks, and persists level.dat on shutdown
    let first_game_time;
    {
        let loaded_cfg = ZCraftConfig::load_or_create(&cfg_path).unwrap();
        let server = ZCraftServer::bind(loaded_cfg.to_server_config())
            .await
            .unwrap();
        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(async move { server.run(rx).await.unwrap() });
        tokio::time::sleep(std::time::Duration::from_millis(180)).await;
        let _ = tx.send(true);
        task.await.unwrap();

        let saved = LevelData::load(world_dir.join("level.dat")).unwrap();
        assert_eq!(saved.level_name, "my_world");
        assert_eq!(saved.seed, 424_242);
        assert!(
            saved.game_time >= 2,
            "expected game_time >= 2, got {}",
            saved.game_time
        );
        assert!(saved.day_time > 1000);
        first_game_time = saved.game_time;
    }

    // Second run: server reloads level.dat and continues advancing time monotonically
    {
        let loaded_cfg = ZCraftConfig::load_or_create(&cfg_path).unwrap();
        let server = ZCraftServer::bind(loaded_cfg.to_server_config())
            .await
            .unwrap();
        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(async move { server.run(rx).await.unwrap() });
        tokio::time::sleep(std::time::Duration::from_millis(180)).await;
        let _ = tx.send(true);
        task.await.unwrap();

        let saved2 = LevelData::load(world_dir.join("level.dat")).unwrap();
        assert_eq!(saved2.seed, 424_242);
        assert!(saved2.game_time > first_game_time);
        assert!(world_dir.join("level.dat_old").exists());
    }

    let _ = std::fs::remove_dir_all(&base_dir);
}

#[tokio::test]
async fn end_to_end_multi_dimension_commands_and_region_persistence() {
    let world_dir = std::env::temp_dir().join(format!("zcraft_4_3_{}", Uuid::new_v4().simple()));
    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 0,
        online_mode: false,
        world_dir: Some(world_dir.clone()),
        ..Default::default()
    };
    let server = ZCraftServer::bind(cfg).await.unwrap();
    let addr = server.local_addr();
    let (tx, rx) = watch::channel(false);
    let server_task = tokio::spawn(async move { server.run(rx).await.unwrap() });

    let (mut alice_s, mut alice_f) = join_offline_player(addr, "Alice", 1).await;
    let (id, _) = alice_f.read_packet(&mut alice_s).await.unwrap();
    assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE);
    drain_join_init_packets(&mut alice_s, &mut alice_f).await;

    // 1. `/tp nether 0 64 0` -> Respawn(minecraft:the_nether) + chunks + position + reply
    let mut cmd_w = PacketWriter::new();
    cmd_w.write_string("tp nether 0 64 0");
    alice_f
        .write_packet(&mut alice_s, ids::PLAY_SB_CHAT_COMMAND, cmd_w.as_slice())
        .await
        .unwrap();

    let mut saw_respawn = false;
    let mut saw_nether_chunk = false;
    let mut saw_reply = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while !(saw_respawn && saw_nether_chunk && saw_reply) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let Ok(packet) = tokio::time::timeout(remaining, alice_f.read_packet(&mut alice_s)).await
        else {
            break;
        };
        let (id, body) = packet.unwrap();
        if id == ids::PLAY_CB_RESPAWN {
            let mut r = PacketReader::new(&body);
            let dim_type_id = r.read_varint().unwrap();
            let dim_id = r.read_identifier().unwrap();
            assert_eq!(dim_id.to_string(), "minecraft:the_nether");
            assert_eq!(dim_type_id, 3);
            saw_respawn = true;
        } else if id == ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT {
            saw_nether_chunk = true;
        } else if id == ids::PLAY_CB_SYSTEM_CHAT {
            let text = decode_system_chat(&body).unwrap().0;
            assert!(text.contains("minecraft:the_nether"), "got: {text}");
            saw_reply = true;
        }
    }
    assert!(
        saw_respawn && saw_nether_chunk && saw_reply,
        "respawn={saw_respawn} nether_chunk={saw_nether_chunk} reply={saw_reply}"
    );

    // 2. Break a block in Nether so chunk (0,0) becomes dirty in DIM-1
    let dig_nether = ServerboundPlayerAction {
        action: ServerboundPlayerAction::START_DESTROY_BLOCK,
        pos: BlockPos::new(0, 63, 0),
        direction: Direction::Up,
        sequence: 11,
    };
    alice_f
        .write_packet(
            &mut alice_s,
            ids::PLAY_SB_PLAYER_ACTION,
            &dig_nether.encode(),
        )
        .await
        .unwrap();
    for _ in 0..32 {
        let (id, _) = alice_f.read_packet(&mut alice_s).await.unwrap();
        if id == ids::PLAY_CB_BLOCK_CHANGED_ACK {
            break;
        }
    }

    // 3. `/dimension end` -> Respawn(minecraft:the_end)
    let mut cmd_w = PacketWriter::new();
    cmd_w.write_string("dimension end");
    alice_f
        .write_packet(&mut alice_s, ids::PLAY_SB_CHAT_COMMAND, cmd_w.as_slice())
        .await
        .unwrap();

    let mut saw_end_respawn = false;
    let mut saw_end_reply = false;
    for _ in 0..20 {
        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        if id == ids::PLAY_CB_RESPAWN {
            let mut r = PacketReader::new(&body);
            let dim_type_id = r.read_varint().unwrap();
            let dim_id = r.read_identifier().unwrap();
            assert_eq!(dim_id.to_string(), "minecraft:the_end");
            assert_eq!(dim_type_id, 2);
            saw_end_respawn = true;
        } else if id == ids::PLAY_CB_SYSTEM_CHAT {
            saw_end_reply = true;
        }
        if saw_end_respawn && saw_end_reply {
            break;
        }
    }
    assert!(saw_end_respawn);

    // 4. Break obsidian platform block in End so chunk (0,0) becomes dirty in DIM1
    let dig_end = ServerboundPlayerAction {
        action: ServerboundPlayerAction::START_DESTROY_BLOCK,
        pos: BlockPos::new(0, 64, 0),
        direction: Direction::Up,
        sequence: 12,
    };
    alice_f
        .write_packet(&mut alice_s, ids::PLAY_SB_PLAYER_ACTION, &dig_end.encode())
        .await
        .unwrap();
    for _ in 0..32 {
        let (id, _) = alice_f.read_packet(&mut alice_s).await.unwrap();
        if id == ids::PLAY_CB_BLOCK_CHANGED_ACK {
            break;
        }
    }

    // 5. `/save-all` flushes dirty chunks across all dimensions
    let mut cmd_w = PacketWriter::new();
    cmd_w.write_string("save-all");
    alice_f
        .write_packet(&mut alice_s, ids::PLAY_SB_CHAT_COMMAND, cmd_w.as_slice())
        .await
        .unwrap();
    let body = loop {
        let (id, body) = alice_f.read_packet(&mut alice_s).await.unwrap();
        if id == ids::PLAY_CB_SYSTEM_CHAT {
            break body;
        }
    };
    let msg = decode_system_chat(&body).unwrap().0;
    assert!(
        msg.contains("Saved ") && msg.contains("dirty chunk") && !msg.contains("Saved 0 "),
        "unexpected save-all msg: {msg}"
    );

    let _ = tx.send(true);
    server_task.await.unwrap();

    assert!(world_dir.join("DIM-1/region/r.0.0.mca").exists());
    assert!(world_dir.join("DIM1/region/r.0.0.mca").exists());

    let _ = std::fs::remove_dir_all(&world_dir);
}

#[tokio::test]
async fn server_level_portal_trigger_transfers_with_coordinate_scale() {
    use zcraft::core::GameRegistries;
    use zcraft::server::{DimensionWorld, END_SPAWN_POS, NETHER_SPAWN_POS, outbound_channel};
    use zcraft::world::{
        DIM_THE_END, DIM_THE_NETHER, DimensionNoiseSettings, DimensionTypeDef, EndChunkGenerator,
        NetherChunkGenerator,
    };

    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let metrics = Arc::new(TickMetrics::default());
    let next_id = Arc::new(AtomicI32::new(10));
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);

    let (mut level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);
    let nether_dim = DimensionTypeDef::nether_default();
    let nether_settings = DimensionNoiseSettings::nether_default();
    level.register_dimension(DimensionWorld {
        id: DIM_THE_NETHER.to_owned(),
        dimension_type_id: 3,
        sea_level: nether_settings.sea_level,
        is_flat: false,
        spawn_pos: NETHER_SPAWN_POS,
        chunks: Arc::new(ChunkManager::in_memory(Arc::new(
            NetherChunkGenerator::new(1, &nether_dim, &nether_settings),
        ))),
        dimension_type: nether_dim,
        entity_activation: Default::default(),
        chunk_unload_delay_secs: 60,
        runtime: Default::default(),
    });
    let end_dim = DimensionTypeDef::end_default();
    let end_settings = DimensionNoiseSettings::end_default();
    level.register_dimension(DimensionWorld {
        id: DIM_THE_END.to_owned(),
        dimension_type_id: 2,
        sea_level: end_settings.sea_level,
        is_flat: false,
        spawn_pos: END_SPAWN_POS,
        chunks: Arc::new(ChunkManager::in_memory(Arc::new(EndChunkGenerator::new(
            1,
            &end_dim,
            &end_settings,
        )))),
        dimension_type: end_dim,
        entity_activation: Default::default(),
        chunk_unload_delay_secs: 60,
        runtime: Default::default(),
    });

    let (out_tx, mut out_rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::new_v4(),
        name: "Traveler".to_owned(),
        properties: vec![],
        view_distance: 0,
        tx: out_tx,
    });
    level.tick().await;
    while out_rx.try_recv().is_ok() {}

    level.handle_player_move(1, Vec3::new(79.5, -48., 80.5), None, None, true);
    // Place a nether_portal block at (80, -48, 80) in Overworld and walk into it
    let nether_portal = GameRegistries::global()
        .block_state_id("minecraft:nether_portal")
        .unwrap();
    level
        .set_world_block(BlockPos::new(80, -48, 80), nether_portal)
        .await;

    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: Vec3::new(80.5, -48.0, 80.5),
        yaw: None,
        pitch: None,
        on_ground: true,
    });
    level.tick().await;

    assert_eq!(level.entity_dimension(1), DIM_THE_NETHER);
    // The scaled target near (10, 0, 10) searches MOTION_BLOCKING ground via Paper's
    // spiral; the nearest hostable surface here is at (2, 64, 3), centered in the portal.
    assert_eq!(level.entity_position(1), Some(Vec3::new(3.0, 64.0, 3.5)));
    assert!(level.with_player(1, |p| p.portal_cooldown).unwrap() > 0);

    let first = level
        .with_player(1, |p| p.pending_teleport_id)
        .flatten()
        .unwrap();
    // Return to Overworld and step into an end_portal block
    assert!(
        level
            .transfer_player_dimension(1, "minecraft:overworld", None)
            .await
    );
    level.with_player_mut(1, |p| p.portal_cooldown = 0).unwrap();

    let second = level
        .with_player(1, |p| p.pending_teleport_id)
        .flatten()
        .unwrap();
    assert_ne!(first, second);
    handle.send(LevelAction::PlayerAcceptTeleport {
        entity_id: 1,
        teleport_id: first,
    });
    level.tick().await;
    assert_eq!(
        level.with_player(1, |p| p.pending_teleport_id),
        Some(Some(second))
    );
    handle.send(LevelAction::PlayerAcceptTeleport {
        entity_id: 1,
        teleport_id: second,
    });
    let end_portal = GameRegistries::global()
        .block_state_id("minecraft:end_portal")
        .unwrap();
    level
        .set_world_block(BlockPos::new(5, -48, 5), end_portal)
        .await;
    handle.send(LevelAction::PlayerMove {
        entity_id: 1,
        position: Vec3::new(5.5, -48.0, 5.5),
        yaw: None,
        pitch: None,
        on_ground: true,
    });
    level.tick().await;

    assert_eq!(level.entity_dimension(1), DIM_THE_END);
    // End portal entry uses the obsidian platform, not the dimension's default spawn.
    assert_eq!(level.entity_position(1), Some(Vec3::new(100.5, 49.0, 0.5)));
}

#[tokio::test]
async fn protocol_parity_end_to_end_move_rot_client_info_attributes_and_disconnect() {
    use zcraft::entity::ItemStack;
    use zcraft::nbt::{NbtCompound, NbtTag};
    use zcraft::protocol::packets::{
        ClientInformation, HashedPatchMap, HashedStack, ServerboundContainerClick,
        ServerboundMovePlayerRot, ServerboundMovePlayerStatusOnly, ServerboundSetCreativeModeSlot,
        decode_disconnect,
    };

    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        view_distance: 1,
        online_mode: false,
        ..Default::default()
    };
    let server = ZCraftServer::bind(cfg).await.unwrap();
    let addr = server.local_addr();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = tokio::spawn(async move { server.run(shutdown_rx).await.unwrap() });

    let (mut alice_s, mut alice_f) = join_offline_player(addr, "ParityAlice", 9).await;
    let (id, _) = alice_f.read_packet(&mut alice_s).await.unwrap();
    assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE);
    drain_join_init_packets(&mut alice_s, &mut alice_f).await;
    let (mut bob_s, mut bob_f) = join_offline_player(addr, "ParityBob", 9).await;
    let (id, _) = bob_f.read_packet(&mut bob_s).await.unwrap();
    assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE);
    let (id, _) = bob_f.read_packet(&mut bob_s).await.unwrap();
    assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE);
    let bob_join = drain_join_init_packets(&mut bob_s, &mut bob_f).await;
    assert_eq!(bob_join, "ParityBob joined the game");
    // Alice receives Bob's PlayerInfoUpdate + spawn packets + join message
    let (id, _) = alice_f.read_packet(&mut alice_s).await.unwrap();
    assert_eq!(id, ids::PLAY_CB_PLAYER_INFO_UPDATE);
    let (id, _) = read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_ADD_ENTITY).await;
    assert_eq!(id, ids::PLAY_CB_ADD_ENTITY);
    let (id, body) = read_expected(&mut alice_s, &mut alice_f, ids::PLAY_CB_SYSTEM_CHAT).await;
    assert_eq!(id, ids::PLAY_CB_SYSTEM_CHAT);
    assert_eq!(
        decode_system_chat(&body).unwrap().0,
        "ParityBob joined the game"
    );

    // 1. MovePlayer.Rot (32) + StatusOnly (33): Alice turns in place -> Bob receives MoveEntityRot (57) + RotateHead (85)
    let rot = ServerboundMovePlayerRot {
        yaw: 120.0,
        pitch: -15.0,
        flags: 1,
    };
    alice_f
        .write_packet(&mut alice_s, ids::PLAY_SB_MOVE_PLAYER_ROT, &rot.encode())
        .await
        .unwrap();
    let status = ServerboundMovePlayerStatusOnly { flags: 1 };
    alice_f
        .write_packet(
            &mut alice_s,
            ids::PLAY_SB_MOVE_PLAYER_STATUS_ONLY,
            &status.encode(),
        )
        .await
        .unwrap();

    let mut saw_move_rot = false;
    let mut saw_rotate_head = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while !(saw_move_rot && saw_rotate_head) && tokio::time::Instant::now() < deadline {
        if let Ok(Ok((id, _))) = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            bob_f.read_packet(&mut bob_s),
        )
        .await
        {
            if id == ids::PLAY_CB_MOVE_ENTITY_ROT {
                saw_move_rot = true;
            } else if id == ids::PLAY_CB_ROTATE_HEAD {
                saw_rotate_head = true;
            }
        }
    }
    assert!(
        saw_move_rot,
        "Bob should receive MoveEntityRot (57) when Alice turns in place"
    );
    assert!(
        saw_rotate_head,
        "Bob should receive RotateHead (85) when Alice turns in place"
    );

    // 2. Play-phase ClientInformation (14) -> updates skin/hand and broadcasts SetEntityData
    let info = ClientInformation {
        language: "en_us".to_owned(),
        view_distance: 1,
        chat_visibility: 0,
        chat_colors: true,
        skin_parts: 0x7F,
        main_hand: 0,
        text_filtering: false,
        allows_listing: true,
        particle_status: 0,
    };
    alice_f
        .write_packet(
            &mut alice_s,
            ids::PLAY_SB_CLIENT_INFORMATION,
            &info.encode(),
        )
        .await
        .unwrap();
    let (id, _) = read_expected(&mut bob_s, &mut bob_f, ids::PLAY_CB_SET_ENTITY_DATA).await;
    assert_eq!(id, ids::PLAY_CB_SET_ENTITY_DATA);

    // 3. Extended ItemComponents in creative armor slot 6 -> echoes ContainerSetSlot + UpdateAttributes (134)
    let mut chest = ItemStack::from_name("minecraft:leather_chestplate", 1).unwrap();
    let comp = chest.components_mut();
    comp.lore = vec!["Parity".to_owned()];
    comp.dyed_color = Some(0x3366CC);
    comp.repair_cost = Some(2);
    let mut custom = NbtCompound::new();
    custom.insert("zcraft", NbtTag::Int(777));
    comp.custom_data = Some(custom);
    let creative_pkt = ServerboundSetCreativeModeSlot {
        slot: 6,
        stack: chest.clone(),
    };
    alice_f
        .write_packet(
            &mut alice_s,
            ids::PLAY_SB_SET_CREATIVE_MODE_SLOT,
            &creative_pkt.encode(),
        )
        .await
        .unwrap();
    let mut saw_slot = false;
    let mut saw_attrs = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while !(saw_slot && saw_attrs) && tokio::time::Instant::now() < deadline {
        if let Ok(Ok((id, body))) = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            alice_f.read_packet(&mut alice_s),
        )
        .await
        {
            if id == ids::PLAY_CB_CONTAINER_SET_SLOT {
                let mut r = PacketReader::new(&body);
                let _cid = r.read_varint().unwrap();
                let _sid = r.read_varint().unwrap();
                let slot = r.read_i16().unwrap();
                if slot == 6 {
                    let decoded = ItemStack::decode_network(&mut r).unwrap();
                    assert_eq!(decoded.components().dyed_color, Some(0x3366CC));
                    assert_eq!(decoded.components().lore, vec!["Parity".to_owned()]);
                    saw_slot = true;
                }
            } else if id == ids::PLAY_CB_UPDATE_ATTRIBUTES {
                saw_attrs = true;
            }
        }
    }
    assert!(
        saw_slot,
        "Alice should receive ContainerSetSlot with extended components"
    );
    assert!(
        saw_attrs,
        "Alice should receive UpdateAttributes (134) after equipping armor"
    );

    // 4. ContainerClick with HashedStack + desynced state_id -> server resyncs ContainerSetContent (18)
    let click = ServerboundContainerClick {
        container_id: 0,
        state_id: 999,
        slot: 36,
        button: 0,
        mode: 0,
        changed_slots: vec![(
            36,
            Some(HashedStack {
                item_id: 1,
                count: 1,
                components: HashedPatchMap::default(),
            }),
        )],
        carried_item: None,
    };
    alice_f
        .write_packet(&mut alice_s, ids::PLAY_SB_CONTAINER_CLICK, &click.encode())
        .await
        .unwrap();
    let (id, _) = read_expected(
        &mut alice_s,
        &mut alice_f,
        ids::PLAY_CB_CONTAINER_SET_CONTENT,
    )
    .await;
    assert_eq!(id, ids::PLAY_CB_CONTAINER_SET_CONTENT);

    // 5. Server shutdown sends PLAY_CB_DISCONNECT (32) encoded as Network NBT TextComponent
    let _ = shutdown_tx.send(true);
    let mut saw_disconnect = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while !saw_disconnect && tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(
            std::time::Duration::from_millis(200),
            alice_f.read_packet(&mut alice_s),
        )
        .await
        {
            Ok(Ok((ids::PLAY_CB_DISCONNECT, body))) => {
                let reason = decode_disconnect(&body).expect("decode NBT disconnect");
                assert_eq!(reason, "Server closed");
                saw_disconnect = true;
            }
            Ok(Ok(_)) => {}
            Ok(Err(_)) => break,
            Err(_) => {}
        }
    }
    assert!(
        saw_disconnect,
        "Alice should receive NBT PLAY_CB_DISCONNECT (32) on shutdown"
    );
    handle.await.unwrap();
}

#[tokio::test]
async fn player_client_info_broadcasts_skin_layers_to_self() {
    use zcraft::server::level::outbound_channel;

    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let metrics = Arc::new(TickMetrics::default());
    let next_id = Arc::new(AtomicI32::new(10));
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);

    let (mut level, handle) = ServerLevel::new(chunks, metrics, next_id, shutdown_tx);
    let (tx, mut rx) = outbound_channel();
    handle.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: Uuid::new_v4(),
        name: "Skinner".to_owned(),
        properties: vec![],
        view_distance: 0,
        tx,
    });
    level.tick().await;
    while rx.try_recv().is_ok() {}

    // ClientInformation from configuration/play carries model customisation (0x7F = all layers).
    handle.send(LevelAction::PlayerClientInfo {
        entity_id: 1,
        skin_parts: 0x7F,
        main_hand: 0,
        view_distance: None,
    });
    level.tick().await;

    let mut saw_self_layers = false;
    while let Ok(pkt) = rx.try_recv() {
        if pkt.id == ids::PLAY_CB_SET_ENTITY_DATA {
            let (entity_id, entries) =
                zcraft::protocol::entity_data::decode_set_entity_data(&pkt.body).unwrap();
            assert_eq!(entity_id, 1);
            if entries.iter().any(|(index, value)| {
                *index == 16
                    && matches!(
                        value,
                        zcraft::protocol::entity_data::EntityDataValue::Byte(0x7F)
                    )
            }) {
                saw_self_layers = true;
            }
        }
    }
    assert!(
        saw_self_layers,
        "own client must receive DATA_SKIN_PARTS so 3D skin layers render"
    );
}
