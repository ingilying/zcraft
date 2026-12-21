//! Player outbound packet channels and spatial/dimensional broadcast routing.
//!
//! Extracted from `ServerLevel` so gameplay subsystems can hold `&PacketBroadcaster`
//! concurrently with `&mut entities` or `&mut dimensions` (split borrows).

use std::collections::HashMap;

use tokio::sync::mpsc;

use crate::core::{ChunkPos, Vec3};
use crate::entity::{Entity, EntityId};

use super::OutboundPacket;

/// Owns all active player outbound channels and handles scoped packet delivery.
#[derive(Default)]
pub struct PacketBroadcaster {
    connections: HashMap<EntityId, mpsc::UnboundedSender<OutboundPacket>>,
}

impl PacketBroadcaster {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, entity_id: EntityId, tx: mpsc::UnboundedSender<OutboundPacket>) {
        self.connections.insert(entity_id, tx);
    }

    pub fn remove(&mut self, entity_id: EntityId) -> Option<mpsc::UnboundedSender<OutboundPacket>> {
        self.connections.remove(&entity_id)
    }

    pub fn get(&self, entity_id: EntityId) -> Option<&mpsc::UnboundedSender<OutboundPacket>> {
        self.connections.get(&entity_id)
    }

    pub fn send_to(&self, entity_id: EntityId, pkt: OutboundPacket) {
        if let Some(tx) = self.connections.get(&entity_id) {
            let _ = tx.send(pkt);
        }
    }

    pub fn send_slice_to(&self, entity_id: EntityId, pkts: &[OutboundPacket]) {
        if let Some(tx) = self.connections.get(&entity_id) {
            for pkt in pkts {
                let _ = tx.send(pkt.clone());
            }
        }
    }

    pub fn send_to_many(&self, targets: impl IntoIterator<Item = EntityId>, pkt: OutboundPacket) {
        for entity_id in targets {
            if let Some(tx) = self.connections.get(&entity_id) {
                let _ = tx.send(pkt.clone());
            }
        }
    }

    pub fn send_slice_to_many(
        &self,
        targets: impl IntoIterator<Item = EntityId>,
        pkts: &[OutboundPacket],
    ) {
        for entity_id in targets {
            if let Some(tx) = self.connections.get(&entity_id) {
                for pkt in pkts {
                    let _ = tx.send(pkt.clone());
                }
            }
        }
    }

    pub fn broadcast(&self, pkt: OutboundPacket) {
        for tx in self.connections.values() {
            let _ = tx.send(pkt.clone());
        }
    }

    pub fn broadcast_slice(&self, pkts: &[OutboundPacket]) {
        for tx in self.connections.values() {
            for pkt in pkts {
                let _ = tx.send(pkt.clone());
            }
        }
    }

    pub fn broadcast_within_range(
        &self,
        entities: &HashMap<EntityId, Entity>,
        origin: Vec3,
        excluded: EntityId,
        range_sq: f64,
        pkt: OutboundPacket,
    ) {
        for (&id, tx) in &self.connections {
            if id == excluded {
                continue;
            }
            if let Some(other) = entities.get(&id)
                && other.transform.position.distance_squared(origin) <= range_sq
            {
                let _ = tx.send(pkt.clone());
            }
        }
    }

    pub fn broadcast_in_dimension(
        &self,
        entities: &HashMap<EntityId, Entity>,
        dim_id: &str,
        pkt: OutboundPacket,
    ) {
        for (&id, tx) in &self.connections {
            if entities.get(&id).is_some_and(|e| e.dimension == dim_id) {
                let _ = tx.send(pkt.clone());
            }
        }
    }

    pub fn broadcast_chunk_in_dimension(
        &self,
        entities: &HashMap<EntityId, Entity>,
        dim_id: &str,
        pos: ChunkPos,
        pkt: OutboundPacket,
    ) {
        for (&id, tx) in &self.connections {
            let Some(entity) = entities.get(&id) else {
                continue;
            };
            if entity.dimension != dim_id {
                continue;
            }
            let in_view = entity.player.as_ref().is_none_or(|p| {
                let radius = p.view_distance + 1;
                (p.current_chunk.x - pos.x).abs() <= radius
                    && (p.current_chunk.z - pos.z).abs() <= radius
            });
            if in_view {
                let _ = tx.send(pkt.clone());
            }
        }
    }

    pub fn broadcast_within_range_in_dimension(
        &self,
        entities: &HashMap<EntityId, Entity>,
        dim_id: &str,
        origin: Vec3,
        excluded: EntityId,
        range_sq: f64,
        pkt: OutboundPacket,
    ) {
        for (&id, tx) in &self.connections {
            if id == excluded {
                continue;
            }
            if let Some(other) = entities.get(&id)
                && other.dimension == dim_id
                && other.transform.position.distance_squared(origin) <= range_sq
            {
                let _ = tx.send(pkt.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcast_shares_zero_copy_bytes_buffer_across_100_receivers() {
        let mut broadcaster = PacketBroadcaster::new();
        let mut receivers = Vec::with_capacity(100);
        for id in 1..=100 {
            let (tx, rx) = mpsc::unbounded_channel();
            broadcaster.insert(id, tx);
            receivers.push(rx);
        }

        let payload = vec![0xABu8; 4096];
        let pkt = OutboundPacket::new(42, payload);
        let expected_ptr = pkt.body.as_ptr();
        broadcaster.broadcast(pkt);

        for rx in &mut receivers {
            let received = rx.try_recv().expect("receiver must get broadcast packet");
            assert_eq!(received.id, 42);
            assert_eq!(received.body.len(), 4096);
            assert_eq!(received.body.as_ptr(), expected_ptr);
        }
    }
}
