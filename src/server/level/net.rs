//! Player outbound packet channels and spatial/dimensional broadcast routing.
//!
//! Extracted from `ServerLevel` so gameplay subsystems can hold `&PacketBroadcaster`
//! concurrently with `&mut entities` or `&mut dimensions` (split borrows).

use std::collections::HashMap;
use std::sync::Mutex;

use tokio::sync::mpsc;

use crate::core::{ChunkPos, Vec3};
use crate::entity::{Entity, EntityId};

use super::OutboundPacket;

#[derive(Default)]
struct BatchState {
    batching: bool,
    buffers: HashMap<EntityId, Vec<OutboundPacket>>,
    flush_count: u64,
}

/// Owns all active player outbound channels and handles scoped packet delivery
/// with per-tick batch buffering (`suspendFlushing` / `resumeFlushing`).
#[derive(Default)]
pub struct PacketBroadcaster {
    connections: HashMap<EntityId, mpsc::UnboundedSender<OutboundPacket>>,
    batch: Mutex<BatchState>,
}

impl PacketBroadcaster {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enables per-tick packet buffering so packets sent to each player during the tick
    /// are collected in strict FIFO order and flushed once at tick end.
    pub fn begin_tick_batch(&self) {
        if let Ok(mut state) = self.batch.lock() {
            state.batching = true;
        }
    }

    /// Disables per-tick buffering and flushes all buffered packets per player in FIFO order.
    /// Returns the total number of packets flushed.
    pub fn flush_tick_batch(&self) -> usize {
        let mut flushed_packets = 0usize;
        if let Ok(mut state) = self.batch.lock() {
            state.batching = false;
            let mut flushed_any_player = false;
            for (&entity_id, buf) in &mut state.buffers {
                if buf.is_empty() {
                    continue;
                }
                if let Some(tx) = self.connections.get(&entity_id) {
                    flushed_packets += buf.len();
                    for pkt in buf.drain(..) {
                        let _ = tx.send(pkt);
                    }
                    flushed_any_player = true;
                } else {
                    buf.clear();
                }
            }
            if flushed_any_player {
                state.flush_count += 1;
            }
        }
        flushed_packets
    }

    /// Returns `true` while per-tick batch buffering is active.
    pub fn is_batching(&self) -> bool {
        self.batch.lock().is_ok_and(|s| s.batching)
    }

    /// Returns the number of tick-end batch flushes that delivered at least one packet.
    pub fn batch_flush_count(&self) -> u64 {
        self.batch.lock().map_or(0, |s| s.flush_count)
    }

    pub fn insert(&mut self, entity_id: EntityId, tx: mpsc::UnboundedSender<OutboundPacket>) {
        self.connections.insert(entity_id, tx);
    }

    pub fn remove(&mut self, entity_id: EntityId) -> Option<mpsc::UnboundedSender<OutboundPacket>> {
        let tx = self.connections.remove(&entity_id);
        if let Ok(mut state) = self.batch.lock()
            && let Some(buf) = state.buffers.remove(&entity_id)
            && let Some(ref sender) = tx
        {
            for pkt in buf {
                let _ = sender.send(pkt);
            }
        }
        tx
    }

    pub fn get(&self, entity_id: EntityId) -> Option<&mpsc::UnboundedSender<OutboundPacket>> {
        self.connections.get(&entity_id)
    }

    pub fn send_to(&self, entity_id: EntityId, pkt: OutboundPacket) {
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            if self.connections.contains_key(&entity_id) {
                state.buffers.entry(entity_id).or_default().push(pkt);
            }
            return;
        }
        if let Some(tx) = self.connections.get(&entity_id) {
            let _ = tx.send(pkt);
        }
    }

    pub fn send_slice_to(&self, entity_id: EntityId, pkts: &[OutboundPacket]) {
        if pkts.is_empty() {
            return;
        }
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            if self.connections.contains_key(&entity_id) {
                state
                    .buffers
                    .entry(entity_id)
                    .or_default()
                    .extend(pkts.iter().cloned());
            }
            return;
        }
        if let Some(tx) = self.connections.get(&entity_id) {
            for pkt in pkts {
                let _ = tx.send(pkt.clone());
            }
        }
    }

    pub fn send_to_many(&self, targets: impl IntoIterator<Item = EntityId>, pkt: OutboundPacket) {
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for entity_id in targets {
                if self.connections.contains_key(&entity_id) {
                    state
                        .buffers
                        .entry(entity_id)
                        .or_default()
                        .push(pkt.clone());
                }
            }
            return;
        }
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
        if pkts.is_empty() {
            return;
        }
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for entity_id in targets {
                if self.connections.contains_key(&entity_id) {
                    state
                        .buffers
                        .entry(entity_id)
                        .or_default()
                        .extend(pkts.iter().cloned());
                }
            }
            return;
        }
        for entity_id in targets {
            if let Some(tx) = self.connections.get(&entity_id) {
                for pkt in pkts {
                    let _ = tx.send(pkt.clone());
                }
            }
        }
    }

    pub fn broadcast(&self, pkt: OutboundPacket) {
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for &entity_id in self.connections.keys() {
                state
                    .buffers
                    .entry(entity_id)
                    .or_default()
                    .push(pkt.clone());
            }
            return;
        }
        for tx in self.connections.values() {
            let _ = tx.send(pkt.clone());
        }
    }

    pub fn broadcast_slice(&self, pkts: &[OutboundPacket]) {
        if pkts.is_empty() {
            return;
        }
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for &entity_id in self.connections.keys() {
                state
                    .buffers
                    .entry(entity_id)
                    .or_default()
                    .extend(pkts.iter().cloned());
            }
            return;
        }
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
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for &id in self.connections.keys() {
                if id == excluded {
                    continue;
                }
                if let Some(other) = entities.get(&id)
                    && other.transform.position.distance_squared(origin) <= range_sq
                {
                    state.buffers.entry(id).or_default().push(pkt.clone());
                }
            }
            return;
        }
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
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for &id in self.connections.keys() {
                if entities.get(&id).is_some_and(|e| e.dimension == dim_id) {
                    state.buffers.entry(id).or_default().push(pkt.clone());
                }
            }
            return;
        }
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
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for &id in self.connections.keys() {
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
                    state.buffers.entry(id).or_default().push(pkt.clone());
                }
            }
            return;
        }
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
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for &id in self.connections.keys() {
                if id == excluded {
                    continue;
                }
                if let Some(other) = entities.get(&id)
                    && other.dimension == dim_id
                    && other.transform.position.distance_squared(origin) <= range_sq
                {
                    state.buffers.entry(id).or_default().push(pkt.clone());
                }
            }
            return;
        }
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

    #[test]
    fn tick_batch_buffers_and_flushes_packets_in_fifo_order() {
        let mut broadcaster = PacketBroadcaster::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        broadcaster.insert(1, tx);

        broadcaster.begin_tick_batch();
        assert!(broadcaster.is_batching());
        broadcaster.send_to(1, OutboundPacket::new(10, vec![1]));
        broadcaster.send_to(1, OutboundPacket::new(20, vec![2]));
        broadcaster.broadcast(OutboundPacket::new(30, vec![3]));

        // Nothing delivered until tick-end flush.
        assert!(rx.try_recv().is_err());

        let flushed = broadcaster.flush_tick_batch();
        assert_eq!(flushed, 3);
        assert_eq!(broadcaster.batch_flush_count(), 1);
        assert!(!broadcaster.is_batching());

        assert_eq!(rx.try_recv().unwrap().id, 10);
        assert_eq!(rx.try_recv().unwrap().id, 20);
        assert_eq!(rx.try_recv().unwrap().id, 30);
        assert!(rx.try_recv().is_err());
    }
}
