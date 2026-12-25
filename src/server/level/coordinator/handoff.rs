//! A single shared receipt per handoff. Only the short ownership transitions are locked.
//! No lock is held across portal preparation, channel waits or other await points.
use super::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static NEXT_TRANSFER: AtomicU64 = AtomicU64::new(1);
pub(super) const TRANSFER_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
enum Ownership {
    Source,
    InTransit(Box<CrossDimensionTransfer>),
    Destination,
    Closed,
}

#[derive(Debug)]
pub struct TransferTicket {
    pub(super) number: u64,
    pub(super) entity_id: EntityId,
    state: Mutex<Ownership>,
}

impl TransferTicket {
    fn new(entity_id: EntityId) -> Self {
        Self {
            number: NEXT_TRANSFER.fetch_add(1, Ordering::Relaxed),
            entity_id,
            state: Mutex::new(Ownership::Source),
        }
    }

    pub(super) fn extract(&self, actor: &mut DimensionActor, target: String) -> bool {
        let mut state = self.state.lock().expect("handoff lock poisoned");
        if !matches!(*state, Ownership::Source) {
            return false;
        }
        let Some(transfer) = actor.extract_entity(self.entity_id, target, None) else {
            return false;
        };
        *state = Ownership::InTransit(Box::new(transfer));
        true
    }

    fn respawn(&self) -> Option<(String, crate::core::BlockPos, f32)> {
        match &*self.state.lock().expect("handoff lock poisoned") {
            Ownership::InTransit(t) => t.entity.respawn_point.clone(),
            _ => None,
        }
    }

    pub(super) fn pending(&self) -> bool {
        matches!(
            *self.state.lock().expect("handoff lock poisoned"),
            Ownership::InTransit(_)
        )
    }

    /// Check indices and move the only payload before recording the new owner.
    pub(super) fn install(&self, actor: &mut DimensionActor) -> bool {
        let mut state = self.state.lock().expect("handoff lock poisoned");
        let Ownership::InTransit(t) = &*state else {
            return false;
        };
        if actor.has_conflict(&t.entity) {
            return false;
        }
        let Ownership::InTransit(t) = std::mem::replace(&mut *state, Ownership::Destination) else {
            unreachable!()
        };
        actor.attach_entity(t.entity, t.connection);
        true
    }

    fn close(&self) -> Ownership {
        std::mem::replace(
            &mut *self.state.lock().expect("handoff lock poisoned"),
            Ownership::Closed,
        )
    }
}

/// Cancellation can happen at any await, including after installation but before the reply.
/// A late message holds the old, closed ticket and cannot claim a newer transfer.
pub(super) struct Handoff<'a> {
    coordinator: &'a mut ServerCoordinator,
    source: DimensionHandle,
    target: DimensionHandle,
    ticket: Arc<TransferTicket>,
    outcome: Option<bool>,
    failed: bool,
}

impl<'a> Handoff<'a> {
    pub(super) fn new(
        coordinator: &'a mut ServerCoordinator,
        entity_id: EntityId,
        source: DimensionHandle,
        target: DimensionHandle,
    ) -> Self {
        Self {
            coordinator,
            source,
            target,
            ticket: Arc::new(TransferTicket::new(entity_id)),
            outcome: None,
            failed: false,
        }
    }

    async fn deliver(&mut self, mut arrival: PortalArrival, send_respawn_protocol: bool) {
        let (reply, rx) = oneshot::channel();
        if !self.source.send(DimensionMessage::Extract {
            ticket: self.ticket.clone(),
            target: self.target.id.clone(),
            reply,
        }) || !matches!(rx.await, Ok(true))
        {
            return;
        }
        let mut override_yaw = None;
        if matches!(arrival, PortalArrival::EndExit)
            && let Some((dim, pos, yaw)) = self.ticket.respawn()
            && let Some(handle) = self.coordinator.dimensions.get(&dim)
            && let Some(stand) = end_exit_spawn(&handle.chunks, &dim, pos).await
        {
            self.target = handle.clone();
            override_yaw = Some(yaw);
            arrival = PortalArrival::Direct(Some(stand));
        }
        let (reply, rx) = oneshot::channel();
        if self.target.send(DimensionMessage::Install {
            ticket: self.ticket.clone(),
            arrival,
            override_yaw,
            send_respawn_protocol,
            reply,
        }) && rx.await.is_err()
        {
            tracing::warn!(
                transfer = self.ticket.number,
                "missing install acknowledgement; checking transfer receipt"
            );
        }
    }

    // On cancellation the restore must enter the source mailbox before replayed input.
    fn resolve(&mut self) -> Option<oneshot::Receiver<bool>> {
        if self.outcome.is_some() {
            return None;
        }
        let state = self.ticket.close();
        if matches!(state, Ownership::Closed) {
            return None;
        }
        self.outcome = Some(matches!(state, Ownership::Destination));
        if let Ownership::InTransit(transfer) = state {
            let (reply, rx) = oneshot::channel();
            if self
                .source
                .send(DimensionMessage::Restore { transfer, reply })
            {
                return Some(rx);
            }
            self.failed = true;
        }
        None
    }

    fn publish(&mut self) -> bool {
        let Some(installed) = self.outcome.take() else {
            return false;
        };
        let id = self.ticket.entity_id;
        let owner = if installed {
            &self.target
        } else {
            &self.source
        };
        if self.failed
            || owner.tx.is_closed()
            || self
                .coordinator
                .router
                .as_ref()
                .is_some_and(|router| !router.finish_transfer(id, owner))
        {
            self.coordinator.abandon_route(id);
            return false;
        }
        if let Some(entry) = self.coordinator.global_players.get_mut(&id) {
            entry.dim_id.clone_from(&owner.id);
        }
        self.coordinator.entity_routes.insert(id, owner.id.clone());
        installed
    }

    pub(super) async fn run(mut self, arrival: PortalArrival, protocol: bool) -> bool {
        let timeout = self.coordinator.transfer_timeout;
        if tokio::time::timeout(timeout, self.deliver(arrival, protocol))
            .await
            .is_err()
        {
            tracing::warn!(
                transfer = self.ticket.number,
                entity = self.ticket.entity_id,
                "dimension handoff timed out"
            );
        }
        if let Some(rx) = self.resolve() {
            match tokio::time::timeout(timeout, rx).await {
                Ok(Ok(true)) => (),
                Ok(_) => self.failed = true,
                Err(_) => tracing::warn!(
                    transfer = self.ticket.number,
                    "restore queued before buffered actions"
                ),
            }
        }
        self.publish()
    }
}

impl Drop for Handoff<'_> {
    fn drop(&mut self) {
        let _ = self.resolve();
        self.publish();
    }
}
