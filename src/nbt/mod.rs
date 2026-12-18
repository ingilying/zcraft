//! Named Binary Tag (NBT) serialization and deserialization (`net.minecraft.nbt`).

pub mod error;
pub mod io;
pub mod mutf8;
pub mod tag;

pub use error::{NbtError, Result};
pub use io::{
    DEFAULT_MAX_DEPTH, DEFAULT_NETWORK_QUOTA, NbtAccounter, read_auto_named_root,
    read_named_compound, read_named_root, read_network_root, write_gzip_named_root,
    write_named_root, write_network_root, write_zlib_named_root,
};
pub use tag::{NbtCompound, NbtTag, TagType};

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_compound() -> NbtCompound {
        let mut inner = NbtCompound::new();
        inner.insert("nested_str", NbtTag::String("hello ⛏️".to_owned()));
        inner.insert("empty_list", NbtTag::List(vec![]));

        let mut root = NbtCompound::new();
        root.insert("byte", NbtTag::Byte(-42));
        root.insert("short", NbtTag::Short(12345));
        root.insert("int", NbtTag::Int(-987_654_321));
        root.insert("long", NbtTag::Long(1_234_567_890_123));
        root.insert("float", NbtTag::Float(3.5));
        root.insert("double", NbtTag::Double(-123.456));
        root.insert("bytes", NbtTag::ByteArray(vec![1, -2, 3]));
        root.insert("ints", NbtTag::IntArray(vec![10, 20, -30]));
        root.insert("longs", NbtTag::LongArray(vec![100, -200]));
        root.insert(
            "list",
            NbtTag::List(vec![
                NbtTag::String("a".to_owned()),
                NbtTag::String("b".to_owned()),
            ]),
        );
        root.insert("inner", NbtTag::Compound(inner));
        root
    }

    #[test]
    fn named_root_roundtrip() {
        let tag = NbtTag::Compound(sample_compound());
        let mut buf = Vec::new();
        write_named_root(&mut buf, "Data", &tag).unwrap();

        let mut cursor = buf.as_slice();
        let (name, decoded) = read_named_root(&mut cursor, &mut NbtAccounter::unlimited()).unwrap();
        assert_eq!(name, "Data");
        assert_eq!(decoded, tag);
        assert!(cursor.is_empty());
    }

    #[test]
    fn network_nameless_root_roundtrip() {
        let tag = NbtTag::Compound(sample_compound());
        let mut buf = Vec::new();
        write_network_root(&mut buf, Some(&tag)).unwrap();

        let mut cursor = buf.as_slice();
        let decoded = read_network_root(
            &mut cursor,
            &mut NbtAccounter::with_quota(DEFAULT_NETWORK_QUOTA),
        )
        .unwrap();
        assert_eq!(decoded, Some(tag));

        // Also test TAG_End root -> None
        let mut end_buf = Vec::new();
        write_network_root(&mut end_buf, None).unwrap();
        assert_eq!(end_buf, vec![0x00]);
        let mut end_cursor = end_buf.as_slice();
        assert_eq!(
            read_network_root(&mut end_cursor, &mut NbtAccounter::unlimited()).unwrap(),
            None
        );
    }

    #[test]
    fn gzip_and_zlib_auto_roundtrip() {
        let tag = NbtTag::Compound(sample_compound());

        let gz = write_gzip_named_root("", &tag).unwrap();
        let (name, decoded_gz) = read_auto_named_root(&gz, &mut NbtAccounter::unlimited()).unwrap();
        assert_eq!(name, "");
        assert_eq!(decoded_gz, tag);

        let zl = write_zlib_named_root("chunk", &tag).unwrap();
        let (name, decoded_zl) = read_auto_named_root(&zl, &mut NbtAccounter::unlimited()).unwrap();
        assert_eq!(name, "chunk");
        assert_eq!(decoded_zl, tag);
    }

    #[test]
    fn enforces_depth_and_quota_limits() {
        let mut deep = NbtCompound::new();
        for _ in 0..10 {
            let mut parent = NbtCompound::new();
            parent.insert("c", NbtTag::Compound(deep));
            deep = parent;
        }
        let mut buf = Vec::new();
        write_named_root(&mut buf, "", &NbtTag::Compound(deep)).unwrap();

        let mut cursor = buf.as_slice();
        let err = read_named_root(&mut cursor, &mut NbtAccounter::with_limits(1024 * 1024, 5))
            .unwrap_err();
        assert!(matches!(err, NbtError::MaxDepthExceeded(5)));

        let mut cursor = buf.as_slice();
        let err = read_named_root(&mut cursor, &mut NbtAccounter::with_limits(8, 512)).unwrap_err();
        assert!(matches!(err, NbtError::QuotaExceeded { limit: 8 }));
    }

    #[test]
    fn parses_real_paper_structure_nbt_if_present() {
        let path = std::path::Path::new(
            "Paper/paper-server/.gradle/caches/paperweight/mache/base/resources/data/minecraft/structure/pillager_outpost/watchtower.nbt",
        );
        if !path.exists() {
            return;
        }
        let raw = std::fs::read(path).unwrap();
        let (name, tag) = read_auto_named_root(&raw, &mut NbtAccounter::unlimited()).unwrap();
        assert_eq!(name, "");
        let NbtTag::Compound(root) = &tag else {
            panic!("expected compound root");
        };
        assert!(root.get_int("DataVersion").is_some());
        assert!(root.get_list("blocks").is_some());
        assert!(root.get_list("palette").is_some());

        // Re-encode and decode back to verify lossless roundtrip on real vanilla structure data.
        let reencoded = write_gzip_named_root(&name, &tag).unwrap();
        let (name2, tag2) =
            read_auto_named_root(&reencoded, &mut NbtAccounter::unlimited()).unwrap();
        assert_eq!(name2, name);
        assert_eq!(tag2, tag);
    }
}
