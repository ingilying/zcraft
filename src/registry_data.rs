//! Official Java 1.21.1 registries generated at build time.
//! Acquisition, JSON conversion and NBT encoding live in build_support/.
//! Runtime only copies pre-encoded packet bodies; no JSON parsing or downloads.

mod generated {
    include!(concat!(env!("OUT_DIR"), "/registries.rs"));
}
pub use generated::{
    MINECRAFT_VERSION, OVERWORLD_CLOCK_ID, OVERWORLD_DIMENSION_ID, PLAINS_BIOME_ID,
    REGISTRY_COUNTS, REGISTRY_NAMES, SOURCE_JAR_SHA1, TAG_COUNTS, TAG_REGISTRY_NAMES,
};

pub fn registry_packets() -> Vec<Vec<u8>> {
    generated::REGISTRY_PACKETS
        .iter()
        .map(|packet| packet.to_vec())
        .collect()
}

/// Full vanilla network-safe tags, using the same dynamic registry IDs as
/// `registry_packets()` and official static registry IDs (not block state IDs).
pub fn tags_packet() -> Vec<u8> {
    generated::TAGS_PACKET.to_vec()
}

/// Resolve a vanilla 1.21.1 biome identifier (with or without `minecraft:`)
/// to its dynamic wire registry ID sent in `minecraft:worldgen/biome`.
pub fn biome_id(name: &str) -> Option<i32> {
    if name.contains(':') {
        biome_tables().by_name.get(name).copied()
    } else {
        biome_tables()
            .by_name
            .get(&format!("minecraft:{name}"))
            .copied()
    }
}

/// Resolve a dynamic wire biome registry ID back to its vanilla 1.21.1 identifier.
pub fn biome_name(id: i32) -> Option<&'static str> {
    usize::try_from(id)
        .ok()
        .and_then(|idx| biome_tables().by_id.get(idx))
        .map(String::as_str)
}

/// Resolve a vanilla 26.3 damage type identifier (with or without `minecraft:`)
/// to its dynamic wire registry ID sent in `minecraft:damage_type`.
pub fn damage_type_id(name: &str) -> Option<i32> {
    if name.contains(':') {
        damage_type_tables().by_name.get(name).copied()
    } else {
        damage_type_tables()
            .by_name
            .get(&format!("minecraft:{name}"))
            .copied()
    }
}

struct RegistryTables {
    by_name: std::collections::HashMap<String, i32>,
    by_id: Vec<String>,
}

fn biome_tables() -> &'static RegistryTables {
    static TABLES: std::sync::LazyLock<RegistryTables> =
        std::sync::LazyLock::new(|| parse_registry_tables("minecraft:worldgen/biome"));
    &TABLES
}

fn damage_type_tables() -> &'static RegistryTables {
    static TABLES: std::sync::LazyLock<RegistryTables> =
        std::sync::LazyLock::new(|| parse_registry_tables("minecraft:damage_type"));
    &TABLES
}

fn parse_registry_tables(target: &str) -> RegistryTables {
    let mut by_name = std::collections::HashMap::new();
    let mut by_id = Vec::new();
    for packet in generated::REGISTRY_PACKETS {
        let mut cursor = RegistryCursor(packet);
        let reg_name = cursor.string();
        if reg_name != target {
            continue;
        }
        let count = cursor.varint();
        by_id.reserve(count);
        for id in 0..count {
            let key = cursor.string();
            by_name.insert(key.clone(), id as i32);
            by_id.push(key);
            if cursor.byte() != 0 {
                let tag = cursor.byte();
                cursor.skip_nbt(tag);
            }
        }
        break;
    }
    RegistryTables { by_name, by_id }
}

struct RegistryCursor<'a>(&'a [u8]);
impl<'a> RegistryCursor<'a> {
    fn take(&mut self, len: usize) -> &'a [u8] {
        let (head, tail) = self.0.split_at(len);
        self.0 = tail;
        head
    }
    fn byte(&mut self) -> u8 {
        self.take(1)[0]
    }
    fn i32(&mut self) -> usize {
        i32::from_be_bytes(self.take(4).try_into().unwrap()) as usize
    }
    fn varint(&mut self) -> usize {
        let mut value = 0;
        for shift in (0..35).step_by(7) {
            let byte = self.byte();
            value |= usize::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
        }
        panic!("invalid VarInt in generated registry packet")
    }
    fn string(&mut self) -> String {
        let len = self.varint();
        String::from_utf8(self.take(len).to_vec()).expect("valid UTF-8 registry key")
    }
    fn skip_nbt_string(&mut self) {
        let len = u16::from_be_bytes(self.take(2).try_into().unwrap()) as usize;
        self.take(len);
    }
    fn skip_nbt(&mut self, id: u8) {
        match id {
            1 => {
                self.take(1);
            }
            2 => {
                self.take(2);
            }
            3 | 5 => {
                self.take(4);
            }
            4 | 6 => {
                self.take(8);
            }
            7 => {
                let len = self.i32();
                self.take(len);
            }
            8 => self.skip_nbt_string(),
            9 => {
                let kind = self.byte();
                let len = self.i32();
                for _ in 0..len {
                    self.skip_nbt(kind);
                }
            }
            10 => loop {
                let kind = self.byte();
                if kind == 0 {
                    break;
                }
                self.skip_nbt_string();
                self.skip_nbt(kind);
            },
            11 | 12 => {
                let len = self.i32();
                self.take(len * if id == 11 { 4 } else { 8 });
            }
            _ => panic!("invalid NBT tag {id} in generated registry packet"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const MAX_PACKET_BYTES: usize = 2_097_150;

    // Independent wire scanner. Check every entry and byte, not just JSON input.
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, len: usize) -> &'a [u8] {
            let (head, tail) = self.0.split_at(len);
            self.0 = tail;
            head
        }
        fn byte(&mut self) -> u8 {
            self.take(1)[0]
        }
        fn int(&mut self) -> usize {
            let value = i32::from_be_bytes(self.take(4).try_into().unwrap());
            assert!(value >= 0);
            value as usize
        }
        fn varint(&mut self) -> usize {
            let mut value = 0;
            for shift in (0..35).step_by(7) {
                let byte = self.byte();
                value |= usize::from(byte & 127) << shift;
                if byte & 128 == 0 {
                    return value;
                }
            }
            panic!("invalid VarInt")
        }
        fn string(&mut self) -> String {
            let len = self.varint();
            String::from_utf8(self.take(len).to_vec()).unwrap()
        }
        fn nbt_string(&mut self) -> String {
            let len = u16::from_be_bytes(self.take(2).try_into().unwrap()) as usize;
            String::from_utf8(self.take(len).to_vec()).unwrap()
        }
        fn payload(&mut self, id: u8) {
            match id {
                1 => {
                    self.take(1);
                }
                2 => {
                    self.take(2);
                }
                3 | 5 => {
                    self.take(4);
                }
                4 | 6 => {
                    self.take(8);
                }
                7 => {
                    let len = self.int();
                    self.take(len);
                }
                8 => {
                    self.nbt_string();
                }
                9 => {
                    let kind = self.byte();
                    let len = self.int();
                    for _ in 0..len {
                        self.payload(kind);
                    }
                }
                10 => loop {
                    let kind = self.byte();
                    if kind == 0 {
                        break;
                    }
                    self.nbt_string();
                    self.payload(kind);
                },
                11 | 12 => {
                    let len = self.int();
                    self.take(len * if id == 11 { 4 } else { 8 });
                }
                _ => panic!("invalid tag {id}"),
            }
        }
    }

    #[test]
    fn all_registries_encode_full_entries_and_fit_frames() {
        let expected = [
            ("minecraft:worldgen/biome", 67),
            ("minecraft:chat_type", 7),
            ("minecraft:trim_pattern", 18),
            ("minecraft:trim_material", 11),
            ("minecraft:wolf_variant", 9),
            ("minecraft:wolf_sound_variant", 7),
            ("minecraft:pig_variant", 3),
            ("minecraft:pig_sound_variant", 3),
            ("minecraft:frog_variant", 3),
            ("minecraft:cat_variant", 11),
            ("minecraft:cat_sound_variant", 2),
            ("minecraft:cow_sound_variant", 2),
            ("minecraft:cow_variant", 3),
            ("minecraft:chicken_sound_variant", 2),
            ("minecraft:chicken_variant", 3),
            ("minecraft:zombie_nautilus_variant", 2),
            ("minecraft:painting_variant", 51),
            ("minecraft:sulfur_cube_archetype", 12),
            ("minecraft:dimension_type", 4),
            ("minecraft:damage_type", 51),
            ("minecraft:banner_pattern", 43),
            ("minecraft:enchantment", 43),
            ("minecraft:jukebox_song", 22),
            ("minecraft:instrument", 8),
            ("minecraft:test_environment", 1),
            ("minecraft:test_instance", 1),
            ("minecraft:dialog", 3),
            ("minecraft:world_clock", 2),
            ("minecraft:timeline", 4),
            ("minecraft:decorated_pot_pattern", 23),
            ("minecraft:block_transformer", 3),
            ("minecraft:block_state_provider", 0),
        ];
        let packets = registry_packets();
        assert_eq!(packets, registry_packets());
        assert_eq!(packets.len(), expected.len());
        for (packet, (name, count)) in packets.iter().zip(expected) {
            assert!(packet.len() < MAX_PACKET_BYTES);
            let mut reader = Reader(packet);
            assert_eq!(reader.string(), name);
            assert_eq!(reader.varint(), count);
            let mut names = BTreeSet::new();
            for id in 0..count {
                let key = reader.string();
                if name == "minecraft:worldgen/biome" && id == 0 {
                    assert_eq!(key, "minecraft:plains");
                }
                if name == "minecraft:dimension_type" && id == 0 {
                    assert_eq!(key, "minecraft:overworld");
                }
                if name == "minecraft:world_clock" && id == 0 {
                    assert_eq!(key, "minecraft:overworld");
                }
                assert!(names.insert(key));
                assert_eq!(reader.byte(), 1);
                let root_tag = reader.byte();
                assert!(matches!(root_tag, 9 | 10));
                reader.payload(root_tag);
            }
            assert!(reader.0.is_empty());
        }
    }

    #[test]
    fn generated_metadata_matches_world_contract() {
        assert_eq!(MINECRAFT_VERSION, "26.3");
        assert_eq!(SOURCE_JAR_SHA1, "33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c");
        assert_eq!(PLAINS_BIOME_ID, 0);
        assert_eq!(OVERWORLD_DIMENSION_ID, 0);
        assert_eq!(OVERWORLD_CLOCK_ID, 0);
        assert_eq!(REGISTRY_NAMES.len(), 32);
        assert_eq!(REGISTRY_COUNTS.iter().sum::<usize>(), 424);
        assert_eq!(TAG_REGISTRY_NAMES.len(), 15);
        assert_eq!(TAG_COUNTS.iter().sum::<usize>(), 773);
        assert!(tags_packet().len() > 1);
    }
}
