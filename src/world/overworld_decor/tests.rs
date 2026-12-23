use super::*;

fn loader() -> Loader {
    Loader::new(Path::new("assets/vanilla/26.3/data/minecraft").to_owned())
}

fn feature(name: &str) -> FeatureKind {
    loader().feature(&Value::String(normalize_id(name)))
}

fn chunk() -> Chunk {
    Chunk::new_empty(ChunkPos::new(0, 0), 0, 4)
}

#[test]
fn paper_feature_indices_and_biomes() {
    let pack = OverworldDecorPack::load_from_datapack(Path::new("assets/vanilla/26.3/data"));
    assert!(pack.portals.is_some());
    for (name, cfg) in &pack.village_features {
        assert!(!matches!(*cfg.feature, FeatureKind::Noop), "{name}");
    }
    for (i, count) in [(24, 4), (60, 29), (62, 6), (76, 44), (77, 44), (93, 1)] {
        let f = pack
            .features
            .iter()
            .find(|f| f.step == 9 && f.index == i)
            .unwrap();
        assert_eq!(f.biomes.len(), count, "index {i}");
        assert!(!step9_handled_existing(i));
    }
    for f in &pack.features {
        if matches!(f.step, 1..=4 | 7) || (f.step == 9 && !step9_handled_existing(f.index)) {
            assert!(
                !matches!(*f.cfg.feature, FeatureKind::Noop),
                "{} / {}",
                f.step,
                f.index
            );
            assert!(!f.biomes.is_empty(), "{} / {}", f.step, f.index);
        }
    }
}

#[test]
fn disk_bamboo_and_vine_use_their_own_placement_rules() {
    let mut chunks = [chunk()];
    let mut w = DecoGrid::new(0, ChunkPos::new(0, 0), 0, 64, &mut chunks);
    let mut rng = WorldgenRandom::new_xoroshiro(10);
    for x in 0..16 {
        for z in 0..16 {
            w.set(x, 2, z, st("minecraft:snow_block"));
        }
    }
    assert!(place_kind(
        &mut w,
        &mut rng,
        &feature("ice_patch"),
        (8, 2, 8),
        0,
        64
    ));
    assert_eq!(w.get(9, 2, 9), st("minecraft:packed_ice"));
    assert_eq!(w.get(12, 2, 8), st("minecraft:snow_block"));
    w.set(8, 2, 8, st("minecraft:dirt"));
    assert!(extra::Extra::Bamboo(1.).place(&mut w, &mut rng, (8, 3, 8)));
    assert_eq!(w.get(8, 2, 8), st("minecraft:podzol"));
    let top = w.heightmap(HmKind::WorldSurface, 8, 8) - 1;
    assert_eq!(state_prop(w.get(8, top, 8), "stage").as_deref(), Some("1"));
    w.set(4, 8, 4, st("minecraft:stone"));
    w.set(4, 7, 3, st("minecraft:stone"));
    assert!(place_vines(&mut w, (4, 7, 4)));
    assert_eq!(state_prop(w.get(4, 7, 4), "up").as_deref(), Some("true"));
    assert!(is_air(w.get(4, 6, 4)));
}

#[test]
fn wells_fossils_and_geodes_write_blocks() {
    let mut chunks = [chunk()];
    let mut w = DecoGrid::new(0, ChunkPos::new(0, 0), 0, 64, &mut chunks);
    let mut rng = WorldgenRandom::new_xoroshiro(42);
    for x in 0..16 {
        for z in 0..16 {
            for y in 0..48 {
                w.set(x, y, z, st("minecraft:stone"));
            }
        }
    }
    assert!(place_kind(
        &mut w,
        &mut rng,
        &feature("desert_well"),
        (8, 47, 8),
        0,
        64
    ));
    assert!(place_kind(
        &mut w,
        &mut rng,
        &feature("fossil_diamonds"),
        (8, 25, 8),
        0,
        64
    ));
    assert!(place_kind(
        &mut w,
        &mut rng,
        &feature("amethyst_geode"),
        (3, 27, 3),
        0,
        64
    ));
    let mut names = HashSet::new();
    for x in 0..16 {
        for z in 0..16 {
            for y in 0..54 {
                let id = w.get(x, y, z);
                if y < 47 || id != 0 {
                    names.insert(block_name(id));
                }
            }
        }
    }
    for name in [
        "sandstone",
        "suspicious_sand",
        "bone_block",
        "calcite",
        "smooth_basalt",
        "air",
        "amethyst_block",
    ] {
        assert!(
            names.contains(&normalize_id(name)),
            "missing {name}: {names:?}"
        );
    }
}

#[test]
fn named_providers_resolve_noise_and_weighted_vine_states() {
    let mut rng = WorldgenRandom::new_xoroshiro(12345);
    let ldr = loader();
    for id in ["flower_meadow", "flower_plain", "flower_flower_forest"] {
        let StateProvider::FlowerNoise(noise) = ldr.provider(&Value::String(normalize_id(id)))
        else {
            panic!("{id}")
        };
        assert_ne!(noise.sample(&mut rng, (18, 70, -12)), 0);
    }
    let head = ldr.provider(&Value::String(normalize_id("cave_vines_head")));
    let mut seen = HashSet::new();
    for _ in 0..100 {
        let s = head.sample(&mut rng);
        assert_eq!(block_name(s), "minecraft:cave_vines");
        seen.insert(s);
    }
    assert_eq!(seen.len(), 6);
}
