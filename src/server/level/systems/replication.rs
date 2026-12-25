use super::super::{DimensionWorld, PacketBroadcaster};
use crate::entity::{EntityIdentity, EntityStore, Transform};
use std::collections::HashMap;

/// Send deltas to existing observers before visibility reconciliation spawns new ones.
pub(in crate::server::level) fn flush_transforms(
    entities: &mut EntityStore,
    dimensions: &mut HashMap<String, DimensionWorld>,
    net: &PacketBroadcaster,
) -> usize {
    let mut changed = 0;
    let mut packets = Vec::with_capacity(2);
    for (ident, tf) in entities.query_mut::<(&EntityIdentity, &mut Transform)>() {
        if !tf.dirty {
            continue;
        }
        tf.dirty = false;
        changed += 1;
        if let Some(dim) = dimensions.get_mut(&ident.dimension)
            && let Some(observers) =
                dim.runtime
                    .tracker
                    .encode_transform_update_into(ident.id, *tf, &mut packets)
        {
            net.send_slice_to_many(observers.iter().copied(), &packets);
        }
    }
    changed
}
