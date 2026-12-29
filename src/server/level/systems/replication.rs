use super::super::{
    DimensionWorld, OutboundPacket, PacketBroadcaster, TickPhase, profile::Profiler,
};
use crate::entity::{EntityIdentity, EntityStore, MobControls, Transform};
use std::collections::HashMap;

/// Send deltas to existing observers before visibility reconciliation spawns new ones.
pub(in crate::server::level) fn flush_transforms(
    entities: &mut EntityStore,
    dimensions: &mut HashMap<String, DimensionWorld>,
    net: &PacketBroadcaster,
    profile: &mut Profiler,
    packets: &mut Vec<OutboundPacket>,
) -> usize {
    let mut changed = 0;
    for dim in dimensions.values_mut() {
        dim.runtime.tracker.begin_sync();
    }
    let mut visit = |ident: &EntityIdentity,
                     tf: &mut Transform,
                     head_yaw: f32,
                     dim: Option<&mut DimensionWorld>| {
        let dirty = std::mem::take(&mut tf.dirty);
        changed += usize::from(dirty);
        let Some(dim) = dim else {
            return;
        };
        let tracker = &mut dim.runtime.tracker;
        if dirty {
            let start = profile.start_detail();
            let observers = tracker.encode_transform_update_into(ident.id, *tf, head_yaw, packets);
            profile.detail(TickPhase::ReplicationEncode, start, packets.len());
            if let Some(observers) = observers {
                let start = profile.start_detail();
                net.send_slice_to_many(observers.iter().copied(), packets);
                profile.detail(
                    TickPhase::ReplicationBroadcast,
                    start,
                    observers.len() * packets.len(),
                );
            }
        }
        tracker.visit(ident, tf);
    };
    // Dimension actors usually own one world. Avoid hashing its name per entity.
    let query = entities.query_mut::<(&EntityIdentity, &mut Transform, Option<&MobControls>)>();
    if dimensions.len() == 1 {
        let (id, dim) = dimensions.iter_mut().next().unwrap();
        for (ident, tf, controls) in query {
            let head_yaw = controls.map_or(tf.yaw, |c| c.head_yaw);
            visit(
                ident,
                tf,
                head_yaw,
                (ident.dimension == *id).then_some(&mut *dim),
            );
        }
    } else {
        for (ident, tf, controls) in query {
            let head_yaw = controls.map_or(tf.yaw, |c| c.head_yaw);
            visit(ident, tf, head_yaw, dimensions.get_mut(&ident.dimension));
        }
    }
    packets.clear();
    changed
}
