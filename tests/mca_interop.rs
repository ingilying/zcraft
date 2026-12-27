//! Bidirectional Anvil `.mca` interoperability checks against vanilla MC 26.3 classes
//! (`RegionFile`, `NbtIo`, and the vanilla palette codecs).
//!
//! When the local `Paper/` paperweight cache is absent (e.g. in clean CI checkouts), the tests
//! print a skip notice and exit cleanly.

use std::path::{Path, PathBuf};
use std::process::Command;

use zcraft::core::{ChunkPos, GameRegistries};
use zcraft::world::{ChunkGenerator, RegionStorage, SuperflatGenerator};

/// Blocks placed / asserted by both directions: `(x, y, z, block id, properties)` in world
/// coordinates. `properties` is `key=value;key=value` (empty for default states).
const SPECS: [(i32, i32, i32, &str, &str); 6] = [
    (3, -48, 5, "minecraft:diamond_ore", ""),
    (7, -30, 9, "minecraft:glowstone", ""),
    (0, -64, 0, "minecraft:stone", ""),
    (15, -49, 15, "minecraft:stone", ""),
    (8, 100, 8, "minecraft:oak_planks", ""),
    // Non-default state: properties must survive both directions
    (4, -48, 4, "minecraft:oak_log", "axis=x"),
];

struct JavaInterop {
    build_dir: PathBuf,
    run_cp: String,
}

fn collect_jars(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jars(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("jar") {
            out.push(path);
        }
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "zcraft_mca_interop_{tag}_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Compiles `tools/mca-interop/RegionInterop.java` against the local vanilla jars.
fn java_interop() -> Option<JavaInterop> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let paperweight = manifest_dir.join("Paper/paper-server/.gradle/caches/paperweight");
    let mc_jar = paperweight.join("taskCache/codebook-minecraft.jar");
    let libs_dir = paperweight.join("jars/minecraft");
    let java_src = manifest_dir.join("tools/mca-interop/RegionInterop.java");

    if !mc_jar.exists() || !libs_dir.exists() {
        eprintln!(
            "Skipping .mca interop test (local Paper cache not found at {})",
            mc_jar.display()
        );
        return None;
    }

    let mut cp_entries = vec![mc_jar, paperweight.join("mache/base/resources")];
    collect_jars(&libs_dir, &mut cp_entries);
    let sep = if cfg!(windows) { ";" } else { ":" };
    let compile_cp = cp_entries
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(sep);

    let build_dir = temp_dir("build");
    let javac = Command::new("javac")
        .arg("-nowarn")
        .arg("-cp")
        .arg(&compile_cp)
        .arg("-d")
        .arg(&build_dir)
        .arg(&java_src)
        .output()
        .expect("failed to invoke javac");
    assert!(
        javac.status.success(),
        "javac failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&javac.stdout),
        String::from_utf8_lossy(&javac.stderr)
    );

    Some(JavaInterop {
        run_cp: format!("{}{sep}{compile_cp}", build_dir.display()),
        build_dir,
    })
}

fn run_java(java: &JavaInterop, args: &[String]) -> String {
    let output = Command::new("java")
        .arg("-cp")
        .arg(&java.run_cp)
        .arg("RegionInterop")
        .args(args)
        .output()
        .expect("failed to invoke java");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "RegionInterop failed (status={:?}):\n--- STDOUT ---\n{stdout}\n--- STDERR ---\n{stderr}",
        output.status
    );
    stdout
}

fn spec_args() -> Vec<String> {
    SPECS
        .iter()
        .map(|(x, y, z, id, props)| {
            if props.is_empty() {
                format!("{x},{y},{z},{id}")
            } else {
                format!("{x},{y},{z},{id};{props}")
            }
        })
        .collect()
}

fn state(name: &str) -> u32 {
    GameRegistries::global()
        .block_state_id(name)
        .unwrap_or_else(|| panic!("missing block {name}"))
}

/// Expected state ID for a spec entry (default state plus its properties).
fn spec_state(name: &str, props: &str) -> u32 {
    let properties: Vec<(String, String)> = props
        .split(';')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').expect("property must be key=value");
            (k.to_owned(), v.to_owned())
        })
        .collect();
    zcraft::core::BlockStateTable::global()
        .state_id(name, &properties)
        .unwrap_or_else(|| panic!("no state for {name} {props}"))
}

#[test]
fn vanilla_classes_read_zcraft_written_region() {
    let Some(java) = java_interop() else {
        return;
    };
    let dir = temp_dir("zcraft_written");

    {
        let mut storage = RegionStorage::open(&dir).unwrap();
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);
        for (x, y, z, id, props) in SPECS {
            chunk.set_block(x as usize, y, z as usize, spec_state(id, props));
        }
        storage.save_chunk(&chunk).unwrap();
    }

    let mut args = vec![
        "verify".to_owned(),
        dir.join("r.0.0.mca").display().to_string(),
        "0".to_owned(),
        "0".to_owned(),
    ];
    args.extend(spec_args());
    let stdout = run_java(&java, &args);
    assert!(
        stdout.contains("MCA_VERIFY_OK"),
        "unexpected output: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&java.build_dir);
}

#[test]
fn zcraft_reads_vanilla_written_region() {
    let Some(java) = java_interop() else {
        return;
    };
    let dir = temp_dir("vanilla_written");

    let mut args = vec![
        "write".to_owned(),
        dir.join("r.0.0.mca").display().to_string(),
        "0".to_owned(),
        "0".to_owned(),
    ];
    args.extend(spec_args());
    let stdout = run_java(&java, &args);
    assert!(
        stdout.contains("MCA_WRITE_OK"),
        "unexpected output: {stdout}"
    );

    let mut storage = RegionStorage::open(&dir).unwrap();
    let chunk = storage
        .load_chunk(ChunkPos::ZERO)
        .unwrap()
        .expect("vanilla-written chunk must load");
    for (x, y, z, id, props) in SPECS {
        assert_eq!(
            chunk.get_block(x as usize, y, z as usize),
            spec_state(id, props),
            "block mismatch at ({x}, {y}, {z})"
        );
    }
    // The non-default state must not have degraded to the block's default state
    let log_default = state("minecraft:oak_log");
    assert_ne!(spec_state("minecraft:oak_log", "axis=x"), log_default);
    assert_eq!(
        chunk.get_block(4, -48, 4),
        spec_state("minecraft:oak_log", "axis=x")
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&java.build_dir);
}

#[test]
fn vanilla_classes_read_zcraft_entity_nbt() {
    use zcraft::core::{BlockPos, Vec3};
    use zcraft::entity::{
        EntityStore, ItemBundle, ItemStack, MobCombatTarget, MobKind, MobNavigation,
        build_mob_entity, entity_to_nbt,
    };
    use zcraft::world::DIM_OVERWORLD;

    let Some(java) = java_interop() else {
        return;
    };
    let dir = temp_dir("zcraft_entities");

    {
        let mut storage = RegionStorage::open(&dir).unwrap();
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);

        let mut store = EntityStore::new();
        let pig_uuid = uuid::Uuid::new_v4();
        store.with_spawn_builder(1, pig_uuid, |b| {
            build_mob_entity(
                b,
                1,
                pig_uuid,
                DIM_OVERWORLD.to_owned(),
                MobKind::Pig,
                Vec3::new(1.5, -48.0, 2.5),
            );
        });
        if let Some((nav, combat)) =
            store.query_one_mut::<(&mut MobNavigation, &mut MobCombatTarget)>(1)
        {
            nav.path = vec![BlockPos::new(1, -48, 3), BlockPos::new(1, -48, 4)];
            nav.path_index = 1;
            nav.repath_cooldown = 7;
            combat.target_uuid = Some(uuid::Uuid::new_v4());
        }

        let mut sword = ItemStack::from_name("minecraft:diamond_sword", 1).unwrap();
        sword.components_mut().damage = Some(7);
        sword.components_mut().custom_name = Some("Excalibur".to_owned());
        let item_uuid = uuid::Uuid::new_v4();
        store.spawn_bundle(
            2,
            item_uuid,
            ItemBundle::new(
                2,
                item_uuid,
                DIM_OVERWORLD.to_owned(),
                sword,
                Vec3::new(3.5, -48.0, 4.5),
                10,
            ),
        );

        chunk.set_saved_entities(vec![
            entity_to_nbt(store.entity_ref(1).unwrap()),
            entity_to_nbt(store.entity_ref(2).unwrap()),
        ]);
        storage.save_chunk(&chunk).unwrap();
    }

    let args = vec![
        "entities".to_owned(),
        dir.join("r.0.0.mca").display().to_string(),
        "0".to_owned(),
        "0".to_owned(),
    ];
    let stdout = run_java(&java, &args);
    assert!(
        stdout.contains("ENTITIES_OK 2"),
        "unexpected output: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&java.build_dir);
}

#[test]
fn zcraft_reads_vanilla_written_entities() {
    use zcraft::core::Vec3;
    use zcraft::entity::{EntityStore, ItemEntityData, MobCore, MobKind, entity_from_nbt};
    use zcraft::nbt::NbtTag;
    use zcraft::world::{DIM_OVERWORLD, RegionFile};

    let Some(java) = java_interop() else {
        return;
    };
    let dir = temp_dir("vanilla_entities");

    let args = vec![
        "writeentities".to_owned(),
        dir.join("r.0.0.mca").display().to_string(),
        "0".to_owned(),
        "0".to_owned(),
        "minecraft:pig|1.5|-48.0|2.5||||".to_owned(),
        "minecraft:item|3.5|-48.0|4.5|minecraft:diamond_sword|1|7|Excalibur".to_owned(),
    ];
    let stdout = run_java(&java, &args);
    assert!(
        stdout.contains("MCA_WRITE_OK"),
        "unexpected output: {stdout}"
    );

    let mut region = RegionFile::open(dir.join("r.0.0.mca")).unwrap();
    let root = region.read_chunk_nbt(0, 0).unwrap().unwrap();
    let entities = root.get_list("entities").expect("entities list").to_vec();
    assert_eq!(entities.len(), 2);

    let mut store = EntityStore::new();
    let mut builder = hecs::EntityBuilder::new();

    let NbtTag::Compound(pig_tag) = &entities[0] else {
        panic!("entity 0 is not a compound");
    };
    let pig_uuid = entity_from_nbt(1, DIM_OVERWORLD, pig_tag, &mut builder).expect("pig must load");
    store.spawn_builder(1, pig_uuid, &mut builder);
    assert_eq!(store.get_comp::<MobCore>(1).unwrap().mob_kind, MobKind::Pig);
    assert_eq!(store.position(1), Some(Vec3::new(1.5, -48.0, 2.5)));
    assert_eq!(store.living(1).unwrap().health, 8.0);

    let NbtTag::Compound(item_tag) = &entities[1] else {
        panic!("entity 1 is not a compound");
    };
    let item_uuid =
        entity_from_nbt(2, DIM_OVERWORLD, item_tag, &mut builder).expect("item entity must load");
    store.spawn_builder(2, item_uuid, &mut builder);
    let item_data = store.get_comp::<ItemEntityData>(2).unwrap();
    let stack = &item_data.stack;
    assert_eq!(stack.count, 1);
    assert_eq!(
        stack.item_id,
        GameRegistries::global()
            .item_id("minecraft:diamond_sword")
            .unwrap()
    );
    assert_eq!(stack.components().damage, Some(7));
    assert_eq!(stack.components().custom_name.as_deref(), Some("Excalibur"));

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&java.build_dir);
}

#[test]
fn vanilla_classes_read_zcraft_block_entities_and_enchanted_items() {
    use zcraft::core::{BlockPos, GameplayTables};
    use zcraft::entity::ItemStack;
    use zcraft::world::BlockEntity;

    let Some(java) = java_interop() else {
        return;
    };
    let dir = temp_dir("zcraft_block_entities");

    {
        let mut storage = RegionStorage::open(&dir).unwrap();
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::ZERO);

        let mut sword = ItemStack::from_name("minecraft:diamond_sword", 1).unwrap();
        let comp = sword.components_mut();
        comp.damage = Some(15);
        comp.unbreakable = true;
        comp.custom_name = Some("Excalibur".to_owned());
        let sharp = GameplayTables::global()
            .enchantment_id("minecraft:sharpness")
            .unwrap() as u16;
        comp.enchantments.push((sharp, 5));

        let mut chest = BlockEntity::new_chest();
        if let BlockEntity::Chest { items } = &mut chest {
            items.insert(0, sword);
        }
        chunk.set_block_entity(BlockPos::new(1, -48, 1), chest);

        chunk.set_block_entity(
            BlockPos::new(2, -48, 1),
            BlockEntity::Sign {
                front_lines: [
                    "Hello".to_owned(),
                    "ZCraft".to_owned(),
                    String::new(),
                    String::new(),
                ],
                back_lines: Default::default(),
            },
        );

        chunk.set_block_entity(
            BlockPos::new(3, -48, 1),
            BlockEntity::Furnace {
                id: "minecraft:furnace",
                burn_time: 1200,
                cook_time: 80,
                lit_total_time: 1600,
                cooking_total_time: 200,
                items: [
                    ItemStack::from_name("minecraft:raw_iron", 4).unwrap(),
                    ItemStack::from_name("minecraft:coal", 2).unwrap(),
                    ItemStack::from_name("minecraft:iron_ingot", 1).unwrap(),
                ],
            },
        );

        let mut hopper = BlockEntity::new_hopper();
        if let BlockEntity::Hopper { items } = &mut hopper {
            items[0] = ItemStack::from_name("minecraft:diamond", 3).unwrap();
        }
        chunk.set_block_entity(BlockPos::new(4, -48, 1), hopper);

        storage.save_chunk(&chunk).unwrap();
    }

    let args = vec![
        "blockentities".to_owned(),
        dir.join("r.0.0.mca").display().to_string(),
        "0".to_owned(),
        "0".to_owned(),
    ];
    let stdout = run_java(&java, &args);
    assert!(
        stdout.contains("BLOCK_ENTITIES_OK 4"),
        "unexpected output: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&java.build_dir);
}

#[test]
fn vanilla_classes_read_zcraft_phase6_light_and_structures() {
    let Some(java) = java_interop() else {
        return;
    };
    let dir = temp_dir("zcraft_phase6_light_structs");
    {
        let mut storage = RegionStorage::open(&dir).unwrap();
        let mut chunk = SuperflatGenerator::default().generate_chunk(ChunkPos::new(0, 0));
        chunk.set_block(4, -48, 4, state("minecraft:torch"));
        chunk.set_structure_start(
            "minecraft:village_plains".to_owned(),
            zcraft::world::BoundingBox::new(0, 60, 0, 15, 75, 15),
        );
        chunk.add_structure_reference("minecraft:village_plains", ChunkPos::new(0, 0));
        chunk.initialize_light();
        storage.save_chunk(&chunk).unwrap();
    }

    let args = vec![
        "phase6verify".to_owned(),
        dir.join("r.0.0.mca").display().to_string(),
        "0".to_owned(),
        "0".to_owned(),
    ];
    let stdout = run_java(&java, &args);
    assert!(
        stdout.contains("PHASE6_MCA_OK"),
        "unexpected output: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&java.build_dir);
}
