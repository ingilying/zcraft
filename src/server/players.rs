//! Online player registry, hotbar state, and multiplayer packet broadcast hub.

use std::collections::HashMap;

use tokio::sync::{RwLock, mpsc};
use uuid::Uuid;

use crate::core::{BlockPos, GameRegistries, Vec3};
use crate::protocol::packets::{
    ProfileProperty, encode_add_entity, encode_block_update, encode_entity_position_sync,
    encode_player_info_add, encode_player_info_remove, encode_remove_entities, encode_rotate_head,
    ids,
};

fn default_hotbar_blocks() -> [u32; 9] {
    let regs = GameRegistries::global();
    let stone = regs.block_id("minecraft:stone").unwrap_or(1);
    let grass = regs.block_id("minecraft:grass_block").unwrap_or(stone);
    let dirt = regs.block_id("minecraft:dirt").unwrap_or(stone);
    let cobble = regs.block_id("minecraft:cobblestone").unwrap_or(stone);
    let bedrock = regs.block_id("minecraft:bedrock").unwrap_or(stone);
    [
        stone, grass, dirt, cobble, bedrock, stone, grass, dirt, cobble,
    ]
}

/// An encoded packet queued for asynchronous delivery to a player's TCP connection.
#[derive(Debug, Clone)]
pub struct OutboundPacket {
    pub id: i32,
    pub body: Vec<u8>,
}

impl OutboundPacket {
    pub fn new(id: i32, body: Vec<u8>) -> Self {
        Self { id, body }
    }
}

/// Active Play-state player record stored in `PlayerRegistry`.
#[derive(Debug, Clone)]
pub struct PlayerRecord {
    pub entity_id: i32,
    pub uuid: Uuid,
    pub name: String,
    pub properties: Vec<ProfileProperty>,
    pub position: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
    pub selected_slot: u8,
    pub hotbar_blocks: [u32; 9],
    pub tx: mpsc::UnboundedSender<OutboundPacket>,
}

/// Thread-safe registry of all players currently in the `Play` state.
#[derive(Default)]
pub struct PlayerRegistry {
    players: RwLock<HashMap<i32, PlayerRecord>>,
}

impl PlayerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a joining player, notifies existing players of the newcomer, and returns
    /// the initial `PlayerInfoUpdate` + `AddEntity` packets the newcomer should receive.
    pub async fn join(
        &self,
        entity_id: i32,
        uuid: Uuid,
        name: String,
        properties: Vec<ProfileProperty>,
        spawn_pos: Vec3,
        tx: mpsc::UnboundedSender<OutboundPacket>,
    ) -> Vec<OutboundPacket> {
        let mut initial_for_newcomer = Vec::new();
        // Send self PlayerInfoUpdate first
        initial_for_newcomer.push(OutboundPacket::new(
            ids::PLAY_CB_PLAYER_INFO_UPDATE,
            encode_player_info_add(uuid, &name, &properties, true),
        ));

        let newcomer_info = OutboundPacket::new(
            ids::PLAY_CB_PLAYER_INFO_UPDATE,
            encode_player_info_add(uuid, &name, &properties, true),
        );
        let player_entity_type_id = GameRegistries::global().player_entity_type_id() as i32;
        let newcomer_spawn = OutboundPacket::new(
            ids::PLAY_CB_ADD_ENTITY,
            encode_add_entity(entity_id, uuid, player_entity_type_id, spawn_pos, 0.0, 0.0),
        );

        let mut map = self.players.write().await;
        for existing in map.values() {
            // Tell newcomer about existing player
            initial_for_newcomer.push(OutboundPacket::new(
                ids::PLAY_CB_PLAYER_INFO_UPDATE,
                encode_player_info_add(existing.uuid, &existing.name, &existing.properties, true),
            ));
            initial_for_newcomer.push(OutboundPacket::new(
                ids::PLAY_CB_ADD_ENTITY,
                encode_add_entity(
                    existing.entity_id,
                    existing.uuid,
                    player_entity_type_id,
                    existing.position,
                    existing.yaw,
                    existing.pitch,
                ),
            ));

            // Tell existing player about newcomer
            let _ = existing.tx.send(newcomer_info.clone());
            let _ = existing.tx.send(newcomer_spawn.clone());
        }

        map.insert(
            entity_id,
            PlayerRecord {
                entity_id,
                uuid,
                name,
                properties,
                position: spawn_pos,
                yaw: 0.0,
                pitch: 0.0,
                on_ground: true,
                selected_slot: 0,
                hotbar_blocks: default_hotbar_blocks(),
                tx,
            },
        );

        initial_for_newcomer
    }

    /// Removes a leaving player and broadcasts `RemoveEntities` + `PlayerInfoRemove` to all others.
    pub async fn leave(&self, entity_id: i32) {
        let mut map = self.players.write().await;
        let Some(removed) = map.remove(&entity_id) else {
            return;
        };

        let remove_ent = OutboundPacket::new(
            ids::PLAY_CB_REMOVE_ENTITIES,
            encode_remove_entities(&[entity_id]),
        );
        let remove_info = OutboundPacket::new(
            ids::PLAY_CB_PLAYER_INFO_REMOVE,
            encode_player_info_remove(&[removed.uuid]),
        );

        for other in map.values() {
            let _ = other.tx.send(remove_ent.clone());
            let _ = other.tx.send(remove_info.clone());
        }
    }

    /// Updates a player's transform and broadcasts `EntityPositionSync` + `RotateHead` to all others.
    pub async fn update_movement(
        &self,
        entity_id: i32,
        position: Vec3,
        yaw: Option<f32>,
        pitch: Option<f32>,
        on_ground: bool,
    ) {
        let mut map = self.players.write().await;
        let (final_yaw, final_pitch) = {
            let Some(player) = map.get_mut(&entity_id) else {
                return;
            };
            player.position = position;
            if let Some(y) = yaw {
                player.yaw = y;
            }
            if let Some(p) = pitch {
                player.pitch = p;
            }
            player.on_ground = on_ground;
            (player.yaw, player.pitch)
        };

        let sync_pkt = OutboundPacket::new(
            ids::PLAY_CB_ENTITY_POSITION_SYNC,
            encode_entity_position_sync(entity_id, position, final_yaw, final_pitch, on_ground),
        );
        let head_pkt = OutboundPacket::new(
            ids::PLAY_CB_ROTATE_HEAD,
            encode_rotate_head(entity_id, final_yaw),
        );

        for (&other_id, other) in map.iter() {
            if other_id != entity_id {
                let _ = other.tx.send(sync_pkt.clone());
                let _ = other.tx.send(head_pkt.clone());
            }
        }
    }

    /// Broadcasts a `ClientboundBlockUpdatePacket` to all online players.
    pub async fn broadcast_block_update(&self, pos: BlockPos, block_state_id: u32) {
        let pkt = OutboundPacket::new(
            ids::PLAY_CB_BLOCK_UPDATE,
            encode_block_update(pos, block_state_id as i32),
        );
        self.broadcast_packet(pkt).await;
    }

    /// Broadcasts any encoded packet to all online players.
    pub async fn broadcast_packet(&self, pkt: OutboundPacket) {
        let map = self.players.read().await;
        for player in map.values() {
            let _ = player.tx.send(pkt.clone());
        }
    }

    /// Queues an encoded packet for a single player by entity ID.
    pub async fn send_to(&self, entity_id: i32, pkt: OutboundPacket) {
        if let Some(player) = self.players.read().await.get(&entity_id) {
            let _ = player.tx.send(pkt);
        }
    }

    pub async fn set_selected_slot(&self, entity_id: i32, slot: u8) {
        if let Some(player) = self.players.write().await.get_mut(&entity_id) {
            player.selected_slot = slot.min(8);
        }
    }

    pub async fn held_block_state(&self, entity_id: i32) -> u32 {
        let map = self.players.read().await;
        map.get(&entity_id)
            .map(|p| p.hotbar_blocks[usize::from(p.selected_slot)])
            .unwrap_or(1)
    }
}
