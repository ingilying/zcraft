//! Vanilla Minecraft Java 26.3 (`DataVersion 5023`) `entities/r.<rx>.<rz>.mca`
//! per-chunk living mob persistence.
use super::{AnvilStorage, DATA_VERSION_26_3};
use crate::{
    game::MobKind,
    world::nbt::{Compound, Tag, read_named_nbt, write_named_nbt},
};
use flate2::{
    Compression,
    read::{GzDecoder, ZlibDecoder},
    write::ZlibEncoder,
};
use std::io::{self, Read, Write};
use uuid::Uuid;

/// Persisted living mob snapshot stored in `entities/r.<rx>.<rz>.mca`.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedMob {
    pub kind: MobKind,
    pub uuid: Uuid,
    pub position: [f64; 3],
    pub velocity: [f64; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub health: f32,
    pub fire_ticks: i16,
    pub on_ground: bool,
    pub fall_distance: f64,
}

fn uuid_to_ints(uuid: Uuid) -> Vec<i32> {
    let b = uuid.as_bytes();
    vec![
        i32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        i32::from_be_bytes([b[4], b[5], b[6], b[7]]),
        i32::from_be_bytes([b[8], b[9], b[10], b[11]]),
        i32::from_be_bytes([b[12], b[13], b[14], b[15]]),
    ]
}

fn uuid_from_ints(ints: &[i32]) -> Option<Uuid> {
    if ints.len() != 4 {
        return None;
    }
    let mut b = [0u8; 16];
    for (i, &word) in ints.iter().enumerate() {
        b[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    Some(Uuid::from_bytes(b))
}

fn encode_mob_nbt(mob: &SavedMob) -> Tag {
    let mut c = Compound::new();
    c.insert("id".into(), Tag::String(mob.kind.id().into()));
    c.insert("UUID".into(), Tag::IntArray(uuid_to_ints(mob.uuid)));
    c.insert(
        "Pos".into(),
        Tag::List(mob.position.into_iter().map(Tag::Double).collect()),
    );
    c.insert(
        "Motion".into(),
        Tag::List(mob.velocity.into_iter().map(Tag::Double).collect()),
    );
    c.insert(
        "Rotation".into(),
        Tag::List(vec![Tag::Float(mob.yaw), Tag::Float(mob.pitch)]),
    );
    c.insert("Health".into(), Tag::Float(mob.health));
    c.insert("Fire".into(), Tag::Short(mob.fire_ticks));
    c.insert("OnGround".into(), Tag::Byte(i8::from(mob.on_ground)));
    c.insert("FallDistance".into(), Tag::Double(mob.fall_distance));
    Tag::Compound(c)
}

fn decode_mob_nbt(c: &Compound) -> Option<SavedMob> {
    let id = c.get("id").and_then(Tag::as_str)?;
    let kind = MobKind::parse(id)?;
    let uuid = c
        .get("UUID")
        .and_then(|t| match t {
            Tag::IntArray(ints) => uuid_from_ints(ints),
            _ => None,
        })
        .unwrap_or_else(|| Uuid::from_u128(rand::random()));
    let position = match c.get("Pos").and_then(Tag::as_list) {
        Some([a, b, d]) => [a.as_double()?, b.as_double()?, d.as_double()?],
        _ => return None,
    };
    let velocity = match c.get("Motion").and_then(Tag::as_list) {
        Some([a, b, d]) => [
            a.as_double().unwrap_or(0.0),
            b.as_double().unwrap_or(0.0),
            d.as_double().unwrap_or(0.0),
        ],
        _ => [0.0; 3],
    };
    let (yaw, pitch) = match c.get("Rotation").and_then(Tag::as_list) {
        Some([y, p]) => (y.as_float().unwrap_or(0.0), p.as_float().unwrap_or(0.0)),
        _ => (0.0, 0.0),
    };
    let max_hp = kind.stats().max_health;
    let health = c
        .get("Health")
        .and_then(Tag::as_float)
        .unwrap_or(max_hp)
        .clamp(0.0, max_hp);
    if health <= 0.0 {
        return None;
    }
    let fire_ticks = c.get("Fire").and_then(Tag::as_short).unwrap_or(0).max(0);
    let on_ground = c.get("OnGround").and_then(Tag::as_byte).unwrap_or(1) != 0;
    let fall_distance = c
        .get("FallDistance")
        .and_then(Tag::as_double)
        .or_else(|| c.get("FallDistance").and_then(Tag::as_float).map(f64::from))
        .unwrap_or(0.0)
        .max(0.0);

    Some(SavedMob {
        kind,
        uuid,
        position,
        velocity,
        yaw,
        pitch,
        health,
        fire_ticks,
        on_ground,
        fall_distance,
    })
}

fn encode_chunk_entities_payload(cx: i32, cz: i32, mobs: &[SavedMob]) -> io::Result<Vec<u8>> {
    let mut root = Compound::new();
    root.insert("DataVersion".into(), Tag::Int(DATA_VERSION_26_3));
    root.insert("Position".into(), Tag::IntArray(vec![cx, cz]));
    root.insert(
        "Entities".into(),
        Tag::List(mobs.iter().map(encode_mob_nbt).collect()),
    );
    let nbt = write_named_nbt("", &root)?;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&nbt)?;
    let compressed = encoder.finish()?;
    let mut payload = Vec::with_capacity(1 + compressed.len());
    payload.push(2); // zlib compression (vanilla Anvil standard)
    payload.extend_from_slice(&compressed);
    Ok(payload)
}

fn decode_chunk_entities_payload(payload: &[u8]) -> io::Result<Vec<SavedMob>> {
    let (&compression, data) = payload.split_first().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "empty Anvil entity payload")
    })?;
    let nbt_bytes = match compression {
        1 => {
            let mut out = Vec::new();
            GzDecoder::new(data).read_to_end(&mut out)?;
            out
        }
        2 => {
            let mut out = Vec::new();
            ZlibDecoder::new(data).read_to_end(&mut out)?;
            out
        }
        3 => data.to_vec(),
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported Anvil entity compression {other}"),
            ));
        }
    };
    let (_, root) = read_named_nbt(&nbt_bytes)?;
    let Some(list) = root.get("Entities").and_then(Tag::as_list) else {
        return Ok(Vec::new());
    };
    let mut mobs = Vec::with_capacity(list.len());
    for entry in list {
        if let Some(compound) = entry.as_compound()
            && let Some(mob) = decode_mob_nbt(compound)
        {
            mobs.push(mob);
        }
    }
    Ok(mobs)
}

impl AnvilStorage {
    /// Load saved mobs for a single chunk from `entities/r.<rx>.<rz>.mca`.
    pub fn load_chunk_entities(&self, cx: i32, cz: i32) -> io::Result<Vec<SavedMob>> {
        let Some(payload) = self.load_region_payload("entities", cx, cz)? else {
            return Ok(Vec::new());
        };
        decode_chunk_entities_payload(&payload)
    }

    /// Save (or clear if empty) entity lists for a batch of chunks in `entities/r.<rx>.<rz>.mca`.
    pub fn save_chunk_entities(&self, chunks: &[([i32; 2], Vec<SavedMob>)]) -> io::Result<usize> {
        if chunks.is_empty() {
            return Ok(0);
        }
        let mut updates = Vec::with_capacity(chunks.len());
        for ([cx, cz], mobs) in chunks {
            let payload = if mobs.is_empty() {
                None
            } else {
                Some(encode_chunk_entities_payload(*cx, *cz, mobs)?)
            };
            updates.push(([*cx, *cz], payload));
        }
        self.save_region_payloads("entities", &updates)
    }

    /// Load all saved mobs across all `entities/r.<rx>.<rz>.mca` files in the world directory.
    /// Returns `(loaded_chunks, mobs)`.
    pub fn load_all_entities(&self) -> io::Result<(Vec<[i32; 2]>, Vec<SavedMob>)> {
        let raw_chunks = self.load_all_region_payloads("entities")?;
        let mut chunks = Vec::with_capacity(raw_chunks.len());
        let mut mobs = Vec::new();
        for (coords, payload) in raw_chunks {
            chunks.push(coords);
            mobs.extend(decode_chunk_entities_payload(&payload)?);
        }
        Ok((chunks, mobs))
    }
}
