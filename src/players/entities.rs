//! Generic non-player world-entity AOI descriptors and batched outbound sync ops.
use super::{Chunk, PlayerControl};
use crate::{
    config::GameMode,
    game::ItemStack,
    protocol::{
        Clientbound,
        packets::{
            play::BundleDelimiter,
            play_entities::{
                EntityHeadRotation, EntityMetadata, EntityPose, EntityTeleport, EntityVelocity,
                SpawnEntity,
            },
        },
    },
    world::{DimensionId, chunk_at},
};
use std::{io, sync::Arc};
use uuid::Uuid;

/// Extensible payload describing a non-player world entity tracked by chunk AOI.
/// New entity families (mobs, projectiles, XP orbs, vehicles) add variants here
/// without changing the chunk-scoped visibility or coalescing machinery.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TrackedEntityData {
    ItemDrop {
        uuid: Uuid,
        stack: ItemStack,
    },
    Mob {
        uuid: Uuid,
        entity_type: i32,
        tracking_range_chunks: i32,
        on_fire: bool,
        health_bits: u32,
    },
}

impl TrackedEntityData {
    /// Vanilla client tracking range in chunks (matching `EntityType.clientTrackingRange()`).
    pub(crate) const fn tracking_range_chunks(&self) -> i32 {
        match self {
            // Vanilla `EntityTypes.ITEM`: `clientTrackingRange(6)` (96 blocks).
            Self::ItemDrop { .. } => 6,
            Self::Mob {
                tracking_range_chunks,
                ..
            } => *tracking_range_chunks,
        }
    }
}

/// Incremental metadata patch applied to an already-tracked world entity.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TrackedEntityPatch {
    ItemDropStack(ItemStack),
    LivingMeta { on_fire: bool, health_bits: u32 },
}

/// Authoritative spatial and sync snapshot of a non-player world entity.
#[derive(Debug, Clone)]
pub(crate) struct TrackedEntity {
    pub id: i32,
    pub dimension: DimensionId,
    pub chunk: Chunk,
    pub position: [f64; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
    pub velocity: [f64; 3],
    pub data: TrackedEntityData,
    /// Monotonic revision bumped on metadata updates (e.g. stack count/equipment/pose).
    pub meta_rev: u64,
    /// Monotonic revision bumped on position or velocity updates.
    pub move_rev: u64,
}

impl TrackedEntity {
    pub(crate) fn item_drop(
        id: i32,
        dimension: DimensionId,
        uuid: Uuid,
        position: [f64; 3],
        velocity: [f64; 3],
        stack: ItemStack,
    ) -> Self {
        Self {
            id,
            dimension,
            chunk: chunk_at(position[0], position[2]),
            position,
            yaw: 0.0,
            pitch: 0.0,
            on_ground: false,
            velocity,
            data: TrackedEntityData::ItemDrop { uuid, stack },
            meta_rev: 0,
            move_rev: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mob(
        id: i32,
        dimension: DimensionId,
        uuid: Uuid,
        entity_type: i32,
        tracking_range_chunks: i32,
        position: [f64; 3],
        yaw: f32,
        pitch: f32,
        velocity: [f64; 3],
        health: f32,
    ) -> Self {
        Self {
            id,
            dimension,
            chunk: chunk_at(position[0], position[2]),
            position,
            yaw,
            pitch,
            on_ground: true,
            velocity,
            data: TrackedEntityData::Mob {
                uuid,
                entity_type,
                tracking_range_chunks,
                on_fire: false,
                health_bits: health.to_bits(),
            },
            meta_rev: 0,
            move_rev: 0,
        }
    }

    pub(crate) fn apply_patch(&mut self, patch: TrackedEntityPatch) -> bool {
        match (&mut self.data, patch) {
            (TrackedEntityData::ItemDrop { stack, .. }, TrackedEntityPatch::ItemDropStack(new)) => {
                if *stack == new {
                    return false;
                }
                *stack = new;
                self.meta_rev = self.meta_rev.wrapping_add(1);
                true
            }
            (
                TrackedEntityData::Mob {
                    on_fire,
                    health_bits,
                    ..
                },
                TrackedEntityPatch::LivingMeta {
                    on_fire: new_fire,
                    health_bits: new_health,
                },
            ) => {
                if *on_fire == new_fire && *health_bits == new_health {
                    return false;
                }
                *on_fire = new_fire;
                *health_bits = new_health;
                self.meta_rev = self.meta_rev.wrapping_add(1);
                true
            }
            _ => false,
        }
    }

    /// Vanilla horizontal client tracking range in blocks (`clientTrackingRange * 16`).
    pub(crate) fn tracking_range_blocks(&self) -> f64 {
        f64::from(self.data.tracking_range_chunks() * 16)
    }

    pub(crate) fn encode_spawn(&self) -> io::Result<[Option<Arc<[u8]>>; 5]> {
        let encode = |packet: Clientbound| packet.encode().map(Arc::<[u8]>::from);
        match self.data {
            TrackedEntityData::ItemDrop { uuid, stack } => {
                // Match vanilla `ServerEntity.addPairing`: wrap spawn + metadata + velocity
                // in `BundleDelimiter` (0x00) so the client applies them atomically on one tick.
                let delimiter = encode(BundleDelimiter.into())?;
                Ok([
                    Some(delimiter.clone()),
                    Some(encode(
                        SpawnEntity::item(self.id, uuid, self.position, self.velocity).into(),
                    )?),
                    Some(encode(EntityMetadata::Item { id: self.id, stack }.into())?),
                    Some(encode(EntityVelocity::new(self.id, self.velocity).into())?),
                    Some(delimiter),
                ])
            }
            TrackedEntityData::Mob {
                uuid,
                entity_type,
                on_fire,
                health_bits,
                ..
            } => {
                let delimiter = encode(BundleDelimiter.into())?;
                let pose = EntityPose::new(self.position, self.yaw, self.pitch, self.on_ground);
                Ok([
                    Some(delimiter.clone()),
                    Some(encode(
                        SpawnEntity::living(self.id, uuid, entity_type, pose, self.velocity).into(),
                    )?),
                    Some(encode(
                        EntityMetadata::Living {
                            id: self.id,
                            on_fire,
                            health_bits,
                        }
                        .into(),
                    )?),
                    Some(encode(EntityVelocity::new(self.id, self.velocity).into())?),
                    Some(delimiter),
                ])
            }
        }
    }

    pub(crate) fn encode_update(
        &self,
        meta_changed: bool,
        move_changed: bool,
    ) -> io::Result<[Option<Arc<[u8]>>; 5]> {
        let encode = |packet: Clientbound| packet.encode().map(Arc::<[u8]>::from);
        let mut out: [Option<Arc<[u8]>>; 5] = Default::default();
        if meta_changed {
            match self.data {
                TrackedEntityData::ItemDrop { stack, .. } => {
                    out[0] = Some(encode(EntityMetadata::Item { id: self.id, stack }.into())?);
                }
                TrackedEntityData::Mob {
                    on_fire,
                    health_bits,
                    ..
                } => {
                    out[0] = Some(encode(
                        EntityMetadata::Living {
                            id: self.id,
                            on_fire,
                            health_bits,
                        }
                        .into(),
                    )?);
                }
            }
        }
        if move_changed {
            let pose = EntityPose::new(self.position, self.yaw, self.pitch, self.on_ground);
            out[1] = Some(encode(
                EntityTeleport { id: self.id, pose }.into(),
            )?);
            out[2] = Some(encode(EntityVelocity::new(self.id, self.velocity).into())?);
            if matches!(self.data, TrackedEntityData::Mob { .. }) {
                out[3] = Some(encode(
                    EntityHeadRotation {
                        id: self.id,
                        yaw: pose.yaw,
                    }
                    .into(),
                )?);
            }
        }
        Ok(out)
    }
}

/// Pre-encoded outbound synchronization operation executed under a single batched
/// `Players::registry` lock acquisition per 20 TPS tick.
#[derive(Debug)]
pub(crate) enum SyncOp {
    BroadcastGlobal(Arc<[u8]>),
    BroadcastSystemChat(Arc<[u8]>),
    PublishWorldUpdates {
        dimension: DimensionId,
        chunk: Chunk,
        updates: Arc<[Arc<[u8]>]>,
    },
    PublishLightChunk {
        dimension: DimensionId,
        chunk: Chunk,
        light: Arc<[u8]>,
    },
    PublishBlocksFor {
        actor: Uuid,
        dimension: DimensionId,
        chunk: Chunk,
        updates: Arc<[Arc<[u8]>]>,
        ack: Arc<[u8]>,
    },
    CorrectBlocksFor {
        player: Uuid,
        corrections: Vec<(Chunk, Arc<[u8]>)>,
        ack: Arc<[u8]>,
    },
    SpawnWorldEntity(Box<TrackedEntity>),
    PatchWorldEntity {
        id: i32,
        patch: TrackedEntityPatch,
    },
    MoveWorldEntity {
        id: i32,
        position: [f64; 3],
        yaw: f32,
        pitch: f32,
        on_ground: bool,
        velocity: [f64; 3],
    },
    /// Deliver a one-shot packet (e.g. `CollectItem`) only to viewers currently
    /// tracking the target world entity's chunk/dimension.
    WorldEntityEvent {
        entity_id: i32,
        packet: Arc<[u8]>,
    },
    RemoveWorldEntities(Vec<i32>),
    UpdatePlayerPose {
        uuid: Uuid,
        pose: EntityPose,
    },
    UpdatePlayerGameMode {
        uuid: Uuid,
        mode: GameMode,
    },
    SendControl {
        uuid: Uuid,
        control: PlayerControl,
    },
    SendPackets {
        uuid: Uuid,
        packets: Vec<Arc<[u8]>>,
    },
    BroadcastToViewersOf {
        uuid: Uuid,
        packet: Arc<[u8]>,
    },
    BroadcastToChunk {
        dimension: DimensionId,
        chunk: Chunk,
        packet: Arc<[u8]>,
    },
}
