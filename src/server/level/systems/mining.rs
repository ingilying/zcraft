use crate::entity::{MiningSession, mining::crack_stage};

pub(crate) enum MiningStep {
    Continue,
    Crack(u8),
    Complete,
    Timeout,
}

/// Keep progression separate from event dispatch, world mutation and packet delivery.
pub(crate) fn advance(session: &mut MiningSession, now: u64, delta: f32) -> MiningStep {
    session.delta = delta;
    session.accumulated = (session.accumulated + delta).min(1.0);
    if session.accumulated >= 1.0 && (session.delayed_destroy || delta >= 1.0) {
        return MiningStep::Complete;
    }
    if session.delayed_destroy && now.saturating_sub(session.delayed_start_tick) >= 20 {
        return MiningStep::Timeout;
    }
    let stage = crack_stage(session.accumulated);
    if stage == session.last_stage {
        MiningStep::Continue
    } else {
        session.last_stage = stage;
        MiningStep::Crack(stage)
    }
}
