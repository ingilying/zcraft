//! Server configuration.

use std::net::SocketAddr;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub motd: String,
    pub max_players: u32,
    pub view_distance: i32,
    pub simulation_distance: i32,
    pub compression_threshold: Option<usize>,
    pub online_mode: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: "127.0.0.1:25565".parse().unwrap(),
            motd: "ZCraft Rust Server (MC 26.3)".to_owned(),
            max_players: 100,
            view_distance: 4,
            simulation_distance: 4,
            compression_threshold: Some(256),
            online_mode: false,
        }
    }
}
