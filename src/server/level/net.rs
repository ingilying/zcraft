//! Player outbound packet channels, backpressure limits, and spatial/dimensional broadcast routing.
//!
//! Extracted from `ServerLevel` so gameplay subsystems can hold `&PacketBroadcaster`
//! concurrently with `&mut entities` or `&mut dimensions` (split borrows).
//!
//! Each connection's outbound queue is bounded by both packet count and total queued payload bytes.
//! Sends from the 20 TPS tick thread are strictly non-blocking: if a slow/stalled client exceeds
//! either limit, its sender is closed and marked overflowed so `ServerLevel` evicts the session
//! without stalling other players or allowing unbounded memory growth.

use rustc_hash::FxHashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{Notify, mpsc};

use crate::core::{ChunkPos, Vec3};
use crate::entity::{EntityId, EntityIdentity, EntityStore, PlayerState, Transform};

use super::OutboundPacket;

/// Default per-connection outbound queue packet limit.
pub const DEFAULT_OUTBOUND_MAX_PACKETS: usize = 8192;

/// Default per-connection outbound queue payload byte budget (16 MiB).
pub const DEFAULT_OUTBOUND_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Failure returned when pushing to a bounded [`OutboundSender`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundSendError {
    /// Connection hit its packet count or payload byte backpressure cap and was closed.
    Overflow,
    /// Receiver was already dropped or the connection was closed.
    Closed,
}

#[derive(Debug)]
struct OutboundQueueState {
    queued_bytes: AtomicUsize,
    max_packets: usize,
    max_bytes: usize,
    overflowed: AtomicBool,
    closed: AtomicBool,
    dropped_packets: AtomicU64,
    overflow_notify: Notify,
}

impl OutboundQueueState {
    fn mark_overflow(&self) {
        self.dropped_packets.fetch_add(1, Ordering::Relaxed);
        let first = !self.overflowed.swap(true, Ordering::AcqRel);
        self.closed.store(true, Ordering::Release);
        if first {
            self.overflow_notify.notify_waiters();
        }
    }
}

/// Bounded, non-blocking outbound packet sender for a single player connection.
#[derive(Debug, Clone)]
pub struct OutboundSender {
    tx: mpsc::Sender<OutboundPacket>,
    state: Arc<OutboundQueueState>,
}

/// Receiving half paired with [`OutboundSender`], tracking in-flight packet/byte budgets.
#[derive(Debug)]
pub struct OutboundReceiver {
    rx: mpsc::Receiver<OutboundPacket>,
    state: Arc<OutboundQueueState>,
}

/// Cloneable async signal that completes once the paired outbound queue overflows.
#[derive(Debug, Clone)]
pub struct OutboundOverflowSignal {
    state: Arc<OutboundQueueState>,
}

impl OutboundOverflowSignal {
    /// Returns whether backpressure overflow has already been triggered.
    pub fn is_triggered(&self) -> bool {
        self.state.overflowed.load(Ordering::Acquire)
    }

    /// Completes once backpressure overflow has been triggered on this connection.
    pub async fn wait(&self) {
        if self.is_triggered() {
            return;
        }
        let notified = self.state.overflow_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_triggered() {
            return;
        }
        notified.await;
    }
}

/// Creates a bounded outbound packet channel with the server default limits
/// ([`DEFAULT_OUTBOUND_MAX_PACKETS`], [`DEFAULT_OUTBOUND_MAX_BYTES`]).
pub fn outbound_channel() -> (OutboundSender, OutboundReceiver) {
    outbound_channel_with_limits(DEFAULT_OUTBOUND_MAX_PACKETS, DEFAULT_OUTBOUND_MAX_BYTES)
}

/// Creates a bounded outbound packet channel capped at `max_packets` and `max_bytes`.
pub fn outbound_channel_with_limits(
    max_packets: usize,
    max_bytes: usize,
) -> (OutboundSender, OutboundReceiver) {
    let max_packets = max_packets.max(1);
    let max_bytes = max_bytes.max(1);
    let (tx, rx) = mpsc::channel(max_packets);
    let state = Arc::new(OutboundQueueState {
        queued_bytes: AtomicUsize::new(0),
        max_packets,
        max_bytes,
        overflowed: AtomicBool::new(false),
        closed: AtomicBool::new(false),
        dropped_packets: AtomicU64::new(0),
        overflow_notify: Notify::new(),
    });
    (
        OutboundSender {
            tx,
            state: Arc::clone(&state),
        },
        OutboundReceiver { rx, state },
    )
}

impl OutboundSender {
    /// Non-blocking enqueue subject to packet count and byte backpressure caps.
    pub fn send(&self, pkt: OutboundPacket) -> Result<(), OutboundSendError> {
        if self.state.closed.load(Ordering::Acquire) {
            return if self.state.overflowed.load(Ordering::Acquire) {
                self.state.dropped_packets.fetch_add(1, Ordering::Relaxed);
                Err(OutboundSendError::Overflow)
            } else {
                Err(OutboundSendError::Closed)
            };
        }

        let len = pkt.body.len();
        if !self.reserve_bytes(len) {
            self.state.mark_overflow();
            return Err(OutboundSendError::Overflow);
        }

        match self.tx.try_send(pkt) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.state.queued_bytes.fetch_sub(len, Ordering::Release);
                self.state.mark_overflow();
                Err(OutboundSendError::Overflow)
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.state.queued_bytes.fetch_sub(len, Ordering::Release);
                self.state.closed.store(true, Ordering::Release);
                Err(OutboundSendError::Closed)
            }
        }
    }

    fn reserve_bytes(&self, len: usize) -> bool {
        self.state
            .queued_bytes
            .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                cur.checked_add(len)
                    .filter(|&next| next <= self.state.max_bytes)
            })
            .is_ok()
    }

    // Reserve the whole FIFO once. A concurrent sender may have used part of the budget
    // since staging. Fall back to individual sends in that case to preserve overflow semantics.
    fn try_flush_batch(&self, buf: &mut PlayerBatchBuf) -> bool {
        if buf.packets.len() < 2 || self.is_closed() {
            return false;
        }
        let Ok(slots) = self.tx.try_reserve_many(buf.packets.len()) else {
            return false;
        };
        if !self.reserve_bytes(buf.bytes) {
            return false;
        }
        for (slot, pkt) in slots.zip(buf.packets.drain(..)) {
            slot.send(pkt);
        }
        true
    }

    /// Marks this queue as overflowed and wakes any waiting connection writer task.
    pub(super) fn mark_overflow(&self) {
        self.state.mark_overflow();
    }

    pub fn is_closed(&self) -> bool {
        self.state.closed.load(Ordering::Acquire) || self.tx.is_closed()
    }

    pub fn is_overflowed(&self) -> bool {
        self.state.overflowed.load(Ordering::Acquire)
    }

    pub fn queued_packets(&self) -> usize {
        self.state.max_packets - self.tx.capacity()
    }

    pub fn queued_bytes(&self) -> usize {
        self.state.queued_bytes.load(Ordering::Acquire)
    }

    pub fn max_packets(&self) -> usize {
        self.state.max_packets
    }

    pub fn max_bytes(&self) -> usize {
        self.state.max_bytes
    }

    pub fn dropped_packets(&self) -> u64 {
        self.state.dropped_packets.load(Ordering::Relaxed)
    }
}

impl OutboundReceiver {
    /// Awaits the next queued outbound packet, releasing its budget on receipt.
    pub async fn recv(&mut self) -> Option<OutboundPacket> {
        let pkt = self.rx.recv().await?;
        self.release(&pkt);
        Some(pkt)
    }

    /// Attempts to pop a queued outbound packet without awaiting.
    pub fn try_recv(&mut self) -> Result<OutboundPacket, mpsc::error::TryRecvError> {
        let pkt = self.rx.try_recv()?;
        self.release(&pkt);
        Ok(pkt)
    }

    /// Returns a standalone signal that can be polled alongside `&mut self` in `tokio::select!`.
    pub fn overflow_signal(&self) -> OutboundOverflowSignal {
        OutboundOverflowSignal {
            state: Arc::clone(&self.state),
        }
    }

    /// Completes once backpressure overflow has been triggered on this connection.
    pub async fn overflowed(&self) {
        self.overflow_signal().wait().await;
    }

    pub fn was_overflowed(&self) -> bool {
        self.state.overflowed.load(Ordering::Acquire)
    }

    pub fn queued_packets(&self) -> usize {
        self.state.max_packets - self.rx.capacity()
    }

    pub fn queued_bytes(&self) -> usize {
        self.state.queued_bytes.load(Ordering::Acquire)
    }

    pub fn dropped_packets(&self) -> u64 {
        self.state.dropped_packets.load(Ordering::Relaxed)
    }

    fn release(&self, pkt: &OutboundPacket) {
        self.state
            .queued_bytes
            .fetch_sub(pkt.body.len(), Ordering::Release);
    }
}

#[derive(Default)]
struct PlayerBatchBuf {
    packets: Vec<OutboundPacket>,
    bytes: usize,
}

#[derive(Default)]
struct BatchState {
    batching: bool,
    buffers: FxHashMap<EntityId, PlayerBatchBuf>,
    overflowed: Vec<EntityId>,
    flush_count: u64,
    buffer_growths: u64,
}

impl BatchState {
    fn record_overflow(&mut self, entity_id: EntityId) {
        if !self.overflowed.contains(&entity_id) {
            self.overflowed.push(entity_id);
        }
    }

    fn push_for(&mut self, entity_id: EntityId, tx: &OutboundSender, pkt: OutboundPacket) {
        self.push_packets(entity_id, tx, std::iter::once(pkt));
    }

    fn push_packets(
        &mut self,
        entity_id: EntityId,
        tx: &OutboundSender,
        packets: impl ExactSizeIterator<Item = OutboundPacket>,
    ) {
        if tx.is_closed() {
            if tx.is_overflowed() {
                self.record_overflow(entity_id);
            }
            return;
        }
        let buf = self.buffers.entry(entity_id).or_default();
        let packet_budget = tx.max_packets() - tx.queued_packets();
        let byte_budget = tx.max_bytes() - tx.queued_bytes();
        if buf.packets.len().saturating_add(packets.len()) <= packet_budget {
            for pkt in packets {
                if buf.bytes.saturating_add(pkt.body.len()) > byte_budget {
                    tx.mark_overflow();
                    break;
                }
                buf.bytes += pkt.body.len();
                self.buffer_growths += u64::from(buf.packets.len() == buf.packets.capacity());
                buf.packets.push(pkt);
            }
            if !tx.is_overflowed() {
                return;
            }
        } else {
            tx.mark_overflow();
        }
        buf.packets.clear();
        buf.bytes = 0;
        self.record_overflow(entity_id);
    }
}

/// Owns all active player outbound channels and handles scoped packet delivery
/// with per-tick batch buffering (`suspendFlushing` / `resumeFlushing`) and backpressure tracking.
#[derive(Default)]
pub struct PacketBroadcaster {
    connections: FxHashMap<EntityId, OutboundSender>,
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
            let mut newly_overflowed = Vec::new();
            for (&entity_id, buf) in &mut state.buffers {
                if buf.packets.is_empty() {
                    continue;
                }
                if let Some(tx) = self.connections.get(&entity_id) {
                    let count = buf.packets.len();
                    if tx.try_flush_batch(buf) {
                        flushed_packets += count;
                        flushed_any_player = true;
                    } else {
                        for pkt in buf.packets.drain(..) {
                            match tx.send(pkt) {
                                Ok(()) => {
                                    flushed_packets += 1;
                                    flushed_any_player = true;
                                }
                                Err(OutboundSendError::Overflow) => {
                                    newly_overflowed.push(entity_id);
                                    break;
                                }
                                Err(OutboundSendError::Closed) => break,
                            }
                        }
                    }
                }
                buf.packets.clear();
                buf.bytes = 0;
            }
            for id in newly_overflowed {
                state.record_overflow(id);
            }
            if flushed_any_player {
                state.flush_count += 1;
            }
        }
        flushed_packets
    }

    /// Drains all players whose outbound queues overflowed since the last call.
    pub fn take_overflowed(&self) -> Vec<EntityId> {
        let mut out = if let Ok(mut state) = self.batch.lock() {
            std::mem::take(&mut state.overflowed)
        } else {
            Vec::new()
        };
        for (&id, tx) in &self.connections {
            if tx.is_overflowed() && !out.contains(&id) {
                out.push(id);
            }
        }
        out
    }

    /// Returns `(total_queued_packets, total_queued_bytes, max_single_player_packets)` across all
    /// connected players (including pending tick batch buffers).
    pub fn outbound_backlog(&self) -> (usize, usize, usize) {
        let batch_guard = self.batch.lock().ok();
        let mut total_packets = 0usize;
        let mut total_bytes = 0usize;
        let mut max_packets = 0usize;
        for (&id, tx) in &self.connections {
            let (bp, bb) = batch_guard
                .as_ref()
                .and_then(|s| s.buffers.get(&id))
                .map_or((0, 0), |b| (b.packets.len(), b.bytes));
            let pkts = tx.queued_packets().saturating_add(bp);
            let bytes = tx.queued_bytes().saturating_add(bb);
            total_packets = total_packets.saturating_add(pkts);
            total_bytes = total_bytes.saturating_add(bytes);
            max_packets = max_packets.max(pkts);
        }
        (total_packets, total_bytes, max_packets)
    }

    /// Returns `true` while per-tick batch buffering is active.
    pub fn is_batching(&self) -> bool {
        self.batch.lock().is_ok_and(|s| s.batching)
    }

    pub(super) fn buffer_growths(&self) -> u64 {
        self.batch.lock().map_or(0, |state| state.buffer_growths)
    }

    /// Returns the number of tick-end batch flushes that delivered at least one packet.
    pub fn batch_flush_count(&self) -> u64 {
        self.batch.lock().map_or(0, |s| s.flush_count)
    }

    pub fn insert(&mut self, entity_id: EntityId, tx: OutboundSender) {
        self.connections.insert(entity_id, tx);
    }

    pub fn remove(&mut self, entity_id: EntityId) -> Option<OutboundSender> {
        let tx = self.connections.remove(&entity_id);
        if let Ok(mut state) = self.batch.lock() {
            state.overflowed.retain(|&id| id != entity_id);
            if let Some(buf) = state.buffers.remove(&entity_id)
                && let Some(ref sender) = tx
                && !sender.is_overflowed()
            {
                for pkt in buf.packets {
                    if sender.send(pkt).is_err() {
                        break;
                    }
                }
            }
        }
        tx
    }

    pub fn get(&self, entity_id: EntityId) -> Option<&OutboundSender> {
        self.connections.get(&entity_id)
    }

    fn deliver_direct(&self, entity_id: EntityId, tx: &OutboundSender, pkt: OutboundPacket) {
        if matches!(tx.send(pkt), Err(OutboundSendError::Overflow))
            && let Ok(mut state) = self.batch.lock()
        {
            state.record_overflow(entity_id);
        }
    }

    pub fn send_to(&self, entity_id: EntityId, pkt: OutboundPacket) {
        let Some(tx) = self.connections.get(&entity_id) else {
            return;
        };
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            state.push_for(entity_id, tx, pkt);
            return;
        }
        self.deliver_direct(entity_id, tx, pkt);
    }

    pub fn send_slice_to(&self, entity_id: EntityId, pkts: &[OutboundPacket]) {
        if pkts.is_empty() {
            return;
        }
        let Some(tx) = self.connections.get(&entity_id) else {
            return;
        };
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            state.push_packets(entity_id, tx, pkts.iter().cloned());
            return;
        }
        for pkt in pkts {
            if let Err(err) = tx.send(pkt.clone()) {
                if err == OutboundSendError::Overflow
                    && let Ok(mut state) = self.batch.lock()
                {
                    state.record_overflow(entity_id);
                }
                break;
            }
        }
    }

    pub fn send_to_many(&self, targets: impl IntoIterator<Item = EntityId>, pkt: OutboundPacket) {
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for entity_id in targets {
                if let Some(tx) = self.connections.get(&entity_id) {
                    state.push_for(entity_id, tx, pkt.clone());
                }
            }
            return;
        }
        for entity_id in targets {
            if let Some(tx) = self.connections.get(&entity_id) {
                self.deliver_direct(entity_id, tx, pkt.clone());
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
                if let Some(tx) = self.connections.get(&entity_id) {
                    state.push_packets(entity_id, tx, pkts.iter().cloned());
                }
            }
            return;
        }
        for entity_id in targets {
            if let Some(tx) = self.connections.get(&entity_id) {
                for pkt in pkts {
                    if let Err(err) = tx.send(pkt.clone()) {
                        if err == OutboundSendError::Overflow
                            && let Ok(mut state) = self.batch.lock()
                        {
                            state.record_overflow(entity_id);
                        }
                        break;
                    }
                }
            }
        }
    }

    pub fn broadcast(&self, pkt: OutboundPacket) {
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for (&entity_id, tx) in &self.connections {
                state.push_for(entity_id, tx, pkt.clone());
            }
            return;
        }
        for (&entity_id, tx) in &self.connections {
            self.deliver_direct(entity_id, tx, pkt.clone());
        }
    }

    pub fn broadcast_slice(&self, pkts: &[OutboundPacket]) {
        if pkts.is_empty() {
            return;
        }
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for (&entity_id, tx) in &self.connections {
                state.push_packets(entity_id, tx, pkts.iter().cloned());
            }
            return;
        }
        for (&entity_id, tx) in &self.connections {
            for pkt in pkts {
                if let Err(err) = tx.send(pkt.clone()) {
                    if err == OutboundSendError::Overflow
                        && let Ok(mut state) = self.batch.lock()
                    {
                        state.record_overflow(entity_id);
                    }
                    break;
                }
            }
        }
    }

    pub fn broadcast_within_range(
        &self,
        entities: &EntityStore,
        origin: Vec3,
        excluded: EntityId,
        range_sq: f64,
        pkt: OutboundPacket,
    ) {
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for (&id, tx) in &self.connections {
                if id == excluded {
                    continue;
                }
                if let Some(pos) = entities.position(id)
                    && pos.distance_squared(origin) <= range_sq
                {
                    state.push_for(id, tx, pkt.clone());
                }
            }
            return;
        }
        for (&id, tx) in &self.connections {
            if id == excluded {
                continue;
            }
            if let Some(pos) = entities.position(id)
                && pos.distance_squared(origin) <= range_sq
            {
                self.deliver_direct(id, tx, pkt.clone());
            }
        }
    }

    pub fn broadcast_in_dimension(
        &self,
        entities: &EntityStore,
        dim_id: &str,
        pkt: OutboundPacket,
    ) {
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for (&id, tx) in &self.connections {
                if entities.identity(id).is_some_and(|i| i.dimension == dim_id) {
                    state.push_for(id, tx, pkt.clone());
                }
            }
            return;
        }
        for (&id, tx) in &self.connections {
            if entities.identity(id).is_some_and(|i| i.dimension == dim_id) {
                self.deliver_direct(id, tx, pkt.clone());
            }
        }
    }

    pub fn broadcast_chunk_in_dimension(
        &self,
        entities: &EntityStore,
        dim_id: &str,
        pos: ChunkPos,
        pkt: OutboundPacket,
    ) {
        let is_in_chunk_view = |id: EntityId| -> bool {
            let mut q = entities.query_one::<(&EntityIdentity, Option<&PlayerState>)>(id);
            let Ok((ident, player)) = q.get() else {
                return false;
            };
            if ident.dimension != dim_id {
                return false;
            }
            player.is_none_or(|p| {
                let radius = p.view_distance + 1;
                (p.current_chunk.x - pos.x).abs() <= radius
                    && (p.current_chunk.z - pos.z).abs() <= radius
            })
        };
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for (&id, tx) in &self.connections {
                if is_in_chunk_view(id) {
                    state.push_for(id, tx, pkt.clone());
                }
            }
            return;
        }
        for (&id, tx) in &self.connections {
            if is_in_chunk_view(id) {
                self.deliver_direct(id, tx, pkt.clone());
            }
        }
    }

    pub fn broadcast_within_range_in_dimension(
        &self,
        entities: &EntityStore,
        dim_id: &str,
        origin: Vec3,
        excluded: EntityId,
        range_sq: f64,
        pkt: OutboundPacket,
    ) {
        let matches = |id: EntityId| -> bool {
            let mut q = entities.query_one::<(&EntityIdentity, &Transform)>(id);
            q.get().is_ok_and(|(ident, tf)| {
                ident.dimension == dim_id && tf.position.distance_squared(origin) <= range_sq
            })
        };
        if let Ok(mut state) = self.batch.lock()
            && state.batching
        {
            for (&id, tx) in &self.connections {
                if id == excluded {
                    continue;
                }
                if matches(id) {
                    state.push_for(id, tx, pkt.clone());
                }
            }
            return;
        }
        for (&id, tx) in &self.connections {
            if id == excluded {
                continue;
            }
            if matches(id) {
                self.deliver_direct(id, tx, pkt.clone());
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
            let (tx, rx) = outbound_channel();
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
    fn batch_reservation_falls_back_if_another_sender_consumes_budget() {
        // Hit the packet cap and the byte cap separately after the batch is staged.
        for (packets, bytes) in [(2, 64), (8, 4)] {
            let mut net = PacketBroadcaster::new();
            let (tx, mut rx) = outbound_channel_with_limits(packets, bytes);
            net.insert(1, tx.clone());
            net.begin_tick_batch();
            net.send_slice_to(
                1,
                &[
                    OutboundPacket::new(2, vec![1, 2]),
                    OutboundPacket::new(3, vec![3, 4]),
                ],
            );
            tx.send(OutboundPacket::new(1, vec![5, 6])).unwrap();
            assert_eq!(net.flush_tick_batch(), 1);
            assert_eq!(net.take_overflowed(), vec![1]);
            assert_eq!(rx.queued_bytes(), 4);
            assert_eq!(rx.try_recv().unwrap().id, 1);
            assert_eq!(rx.try_recv().unwrap().id, 2);
            assert_eq!(rx.queued_bytes(), 0);
            assert_eq!(rx.queued_packets(), 0);
        }
    }

    #[test]
    fn shared_slice_respects_each_observers_byte_limit_and_reuses_capacity() {
        let mut net = PacketBroadcaster::new();
        let (slow, slow_rx) = outbound_channel_with_limits(8, 3);
        let (fast, mut fast_rx) = outbound_channel_with_limits(2, 4);
        net.insert(1, slow);
        net.insert(2, fast);
        let pkts = [
            OutboundPacket::new(2, vec![1, 2]),
            OutboundPacket::new(3, vec![3, 4]),
        ];
        let mut growths = 0;
        for round in 0..2 {
            net.begin_tick_batch();
            net.send_slice_to_many([1, 2], &pkts);
            assert_eq!(net.flush_tick_batch(), 2);
            assert_eq!(net.take_overflowed(), vec![1]);
            assert_eq!(slow_rx.queued_packets(), 0);
            assert_eq!(fast_rx.queued_bytes(), 4);
            for packet in &pkts {
                let received = fast_rx.try_recv().unwrap();
                assert_eq!(received.id, packet.id);
                assert_eq!(received.body.as_ptr(), packet.body.as_ptr());
            }
            assert_eq!(fast_rx.queued_bytes(), 0);
            if round == 0 {
                growths = net.buffer_growths();
            } else {
                assert_eq!(net.buffer_growths(), growths);
            }
        }
    }

    #[test]
    fn tick_batch_buffers_and_flushes_packets_in_fifo_order() {
        let mut broadcaster = PacketBroadcaster::new();
        let (tx, mut rx) = outbound_channel();
        broadcaster.insert(1, tx);

        broadcaster.begin_tick_batch();
        assert!(broadcaster.is_batching());
        broadcaster.send_to(1, OutboundPacket::new(10, vec![1]));
        broadcaster.send_to(1, OutboundPacket::new(20, vec![2]));
        broadcaster.broadcast(OutboundPacket::new(30, vec![3]));

        // Nothing delivered until tick-end flush.
        assert!(rx.try_recv().is_err());
        assert_eq!(broadcaster.outbound_backlog(), (3, 3, 3));

        let flushed = broadcaster.flush_tick_batch();
        assert_eq!(flushed, 3);
        assert_eq!(broadcaster.batch_flush_count(), 1);
        assert!(!broadcaster.is_batching());

        assert_eq!(rx.try_recv().unwrap().id, 10);
        assert_eq!(rx.try_recv().unwrap().id, 20);
        assert_eq!(rx.try_recv().unwrap().id, 30);
        assert!(rx.try_recv().is_err());
        assert_eq!(broadcaster.outbound_backlog(), (0, 0, 0));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn concurrent_senders_and_receiver_keep_backlog_bounded() {
        const COUNT: usize = 8192;
        let (tx, mut rx) = outbound_channel_with_limits(2 * COUNT, 2 * COUNT);
        let mut producers = Vec::new();
        for id in [1, 2] {
            let tx = tx.clone();
            producers.push(tokio::spawn(async move {
                for _ in 0..COUNT {
                    tx.send(OutboundPacket::new(id, vec![1])).unwrap();
                    assert!(tx.queued_packets() <= tx.max_packets());
                }
            }));
        }
        for _ in 0..2 * COUNT {
            rx.recv().await.unwrap();
            assert!(rx.queued_packets() <= tx.max_packets());
        }
        for task in producers {
            task.await.unwrap();
        }
        assert_eq!((tx.queued_packets(), tx.queued_bytes()), (0, 0));
        assert!(!tx.is_overflowed());
        drop(rx);
        assert_eq!(
            tx.send(OutboundPacket::new(1, vec![1])),
            Err(OutboundSendError::Closed)
        );
        assert_eq!((tx.queued_packets(), tx.queued_bytes()), (0, 0));
    }

    #[test]
    fn outbound_queue_enforces_packet_and_byte_backpressure() {
        let (tx, mut rx) = outbound_channel_with_limits(2, 100);
        assert!(tx.send(OutboundPacket::new(1, vec![0; 10])).is_ok());
        assert!(tx.send(OutboundPacket::new(2, vec![0; 10])).is_ok());
        assert_eq!(tx.queued_packets(), 2);
        assert_eq!(tx.queued_bytes(), 20);
        assert_eq!(
            tx.send(OutboundPacket::new(3, vec![0; 10])),
            Err(OutboundSendError::Overflow)
        );
        assert!(tx.is_overflowed());
        assert!(tx.is_closed());
        assert!(rx.was_overflowed());
        assert_eq!(rx.dropped_packets(), 1);

        // Existing packets drain cleanly and release byte counters.
        assert_eq!(rx.try_recv().unwrap().id, 1);
        assert_eq!(rx.try_recv().unwrap().id, 2);
        assert_eq!(rx.queued_packets(), 0);
        assert_eq!(rx.queued_bytes(), 0);

        // Byte budget cap triggers independently of packet count.
        let (tx_b, rx_b) = outbound_channel_with_limits(100, 32);
        assert!(tx_b.send(OutboundPacket::new(1, vec![0; 20])).is_ok());
        assert_eq!(
            tx_b.send(OutboundPacket::new(2, vec![0; 20])),
            Err(OutboundSendError::Overflow)
        );
        assert!(rx_b.was_overflowed());
        assert_eq!(tx_b.queued_bytes(), 20);
    }

    #[test]
    fn broadcaster_records_overflowed_players_during_batch_without_affecting_healthy_peers() {
        let mut broadcaster = PacketBroadcaster::new();
        let (slow_tx, slow_rx) = outbound_channel_with_limits(2, 1024);
        let (fast_tx, mut fast_rx) = outbound_channel_with_limits(16, 1024);
        broadcaster.insert(1, slow_tx);
        broadcaster.insert(2, fast_tx);

        broadcaster.begin_tick_batch();
        for i in 0..4 {
            broadcaster.broadcast(OutboundPacket::new(i, vec![1, 2, 3]));
        }
        broadcaster.flush_tick_batch();

        assert_eq!(broadcaster.take_overflowed(), vec![1]);
        assert!(slow_rx.was_overflowed());
        assert!(!fast_rx.was_overflowed());
        for i in 0..4 {
            assert_eq!(fast_rx.try_recv().unwrap().id, i);
        }
    }
}
