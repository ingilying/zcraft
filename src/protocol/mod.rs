//! Minecraft network protocol codecs, framing, encryption, and packet definitions
//! (`net.minecraft.network`, MC 26.3 / Protocol 777).

pub mod codec;
pub mod crypto;
pub mod entity_data;
pub mod error;
pub mod frame;
pub mod item_codec;
pub mod packets;

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::core::{Identifier, Registry};

pub use codec::{PacketReader, PacketWriter, varint_len};
pub use crypto::{
    Aes128Cfb8Cipher, Aes128Cfb8Decryptor, Aes128Cfb8Encryptor, ServerKeypair,
    generate_verify_token, minecraft_server_hash, offline_player_uuid,
};
pub use error::{ProtocolError, Result};
pub use frame::{PacketFramer, PacketReaderHalf, PacketWriterHalf};

/// Connection protocol phases (`net.minecraft.network.ConnectionProtocol`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionState {
    Handshake,
    Status,
    Login,
    Configuration,
    Play,
}

/// Packet flow direction (`net.minecraft.network.protocol.PacketFlow`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PacketDirection {
    Serverbound,
    Clientbound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacketEntry {
    pub id: u32,
    pub identifier: Identifier,
    pub java_const: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StatePackets {
    pub serverbound: Vec<PacketEntry>,
    pub clientbound: Vec<PacketEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PacketManifest {
    pub mc_version: String,
    pub protocol_version: i32,
    pub states: HashMap<ConnectionState, StatePackets>,
}

impl PacketManifest {
    /// Parses the generated `assets/generated/packets.json` manifest.
    pub fn from_json_str(json: &str) -> std::result::Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Builds a frozen `Registry<String>` (mapping sequential packet ID <-> `Identifier` <-> Java constant)
    /// for a given protocol state and direction.
    pub fn build_registry(
        &self,
        state: ConnectionState,
        direction: PacketDirection,
    ) -> Option<Registry<String>> {
        let state_packets = self.states.get(&state)?;
        let entries = match direction {
            PacketDirection::Serverbound => &state_packets.serverbound,
            PacketDirection::Clientbound => &state_packets.clientbound,
        };
        let reg_name = Identifier::new(
            "zcraft",
            format!("packets/{state:?}/{direction:?}").to_lowercase(),
        )
        .ok()?;
        let mut reg = Registry::new(reg_name);
        for (idx, entry) in entries.iter().enumerate() {
            debug_assert_eq!(entry.id as usize, idx);
            reg.register(entry.identifier.clone(), entry.java_const.clone())
                .ok()?;
        }
        reg.freeze();
        Some(reg)
    }
}

/// Embedded Protocol 777 packet manifest extracted from Paper 26.3.
pub const PACKETS_JSON: &str = include_str!("../../assets/generated/packets.json");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{MC_VERSION, PROTOCOL_VERSION};

    #[test]
    fn loads_embedded_protocol_777_manifest() {
        let manifest = PacketManifest::from_json_str(PACKETS_JSON).unwrap();
        assert_eq!(manifest.mc_version, MC_VERSION);
        assert_eq!(manifest.protocol_version, PROTOCOL_VERSION);

        let hs = manifest
            .build_registry(ConnectionState::Handshake, PacketDirection::Serverbound)
            .unwrap();
        assert_eq!(hs.len(), 1);
        assert_eq!(
            hs.id_of(&Identifier::parse("minecraft:intention").unwrap()),
            Some(0)
        );

        let play_cb = manifest
            .build_registry(ConnectionState::Play, PacketDirection::Clientbound)
            .unwrap();
        assert_eq!(
            play_cb.id_of(&Identifier::parse("minecraft:bundle_delimiter").unwrap()),
            Some(0)
        );
        assert_eq!(
            play_cb.id_of(&Identifier::parse("minecraft:login").unwrap()),
            Some(packets::ids::PLAY_CB_LOGIN as u32)
        );
        assert_eq!(
            play_cb.id_of(&Identifier::parse("minecraft:player_position").unwrap()),
            Some(packets::ids::PLAY_CB_PLAYER_POSITION as u32)
        );
        assert_eq!(
            play_cb.id_of(&Identifier::parse("minecraft:level_chunk_with_light").unwrap()),
            Some(packets::ids::PLAY_CB_LEVEL_CHUNK_WITH_LIGHT as u32)
        );
    }
}
