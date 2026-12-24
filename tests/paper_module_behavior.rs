//! Behavior comparisons against Minecraft 26.3 classes from the pinned Paper checkout.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicI32;
use std::sync::{Arc, OnceLock};

use serde::Deserialize;
use tokio::sync::watch;
use zcraft::core::{BlockPos, BlockStateTable, Direction, GameRegistries, TagRegistry};
use zcraft::entity::ItemStack;
use zcraft::entity::ai::{GOAL_LOOK, GOAL_MOVE, GoalDefinition, GoalSelector, MobGoal};
use zcraft::entity::mining::calc_destroy_progress;
use zcraft::server::level::ServerLevel;
use zcraft::server::tick::TickMetrics;
use zcraft::world::block_transformer::{TransformContext, apply_transformer};
use zcraft::world::placement::{
    BlockPlacementContext, can_be_replaced, is_slab_merge, resolve_placement_state,
};
use zcraft::world::{BlockEntity, BlockTransformerPack, ChunkManager, SuperflatGenerator};

const FIXTURE: &str = "tests/fixtures/paper_module_behavior.json";
const CHEST_SLOTS: usize = 27;

#[derive(Deserialize)]
struct Scenarios {
    transforms: Vec<TransformCase>,
    hopper_pushes: Vec<HopperCase>,
    placements: Vec<PlacementCase>,
    mining: Vec<MiningCase>,
}

#[derive(Deserialize)]
struct TransformCase {
    name: String,
    tool: String,
    block: String,
    axis: Option<String>,
    above: String,
    face: String,
}

#[derive(Deserialize)]
struct HopperCase {
    name: String,
    source_count: u8,
    destination: Vec<u8>,
}

#[derive(Deserialize)]
struct PlacementCase {
    name: String,
    block: String,
    existing: String,
    face: String,
    click_y: f32,
    yaw: f32,
}

#[derive(Deserialize)]
struct MiningCase {
    name: String,
    block: String,
    tool: Option<String>,
    #[serde(default)]
    airborne: bool,
    #[serde(default)]
    underwater: bool,
    #[serde(default)]
    haste: u8,
    #[serde(default)]
    fatigue: u8,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct TransformResult {
    state: u32,
    damage: u32,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct HopperResult {
    source_count: u8,
    destination: [u8; CHEST_SLOTS],
}

#[derive(Debug, Deserialize)]
struct PlacementResult {
    replace_clicked: bool,
    state: u32,
}

#[derive(Deserialize)]
struct MiningResult {
    delta: f32,
    can_harvest: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EndProgression {
    frame_states: [u32; 4],
    matches: Vec<bool>,
    rings: std::collections::BTreeMap<i64, Vec<[i32; 2]>>,
    eye_velocities: Vec<[f64; 3]>,
}

#[derive(Deserialize)]
struct Reference {
    transforms: Vec<Option<TransformResult>>,
    hopper_pushes: Vec<HopperResult>,
    placements: Vec<PlacementResult>,
    mining: Vec<MiningResult>,
    #[serde(rename = "endProgression")]
    end_progression: EndProgression,
    #[serde(rename = "goalTrace")]
    goal_trace: Vec<Vec<String>>,
}

#[test]
fn goal_selector_matches_paper_reference() {
    let Some(reference) = reference() else {
        return;
    };
    let definitions = [
        GoalDefinition {
            goal: MobGoal::RandomStroll,
            priority: 8,
            flags: GOAL_MOVE,
            interruptible: true,
        },
        GoalDefinition {
            goal: MobGoal::TemptAndBreed,
            priority: 2,
            flags: GOAL_MOVE | GOAL_LOOK,
            interruptible: true,
        },
        GoalDefinition {
            goal: MobGoal::Panic,
            priority: 1,
            flags: GOAL_MOVE,
            interruptible: true,
        },
        GoalDefinition {
            goal: MobGoal::EndermanAnger,
            priority: 3,
            flags: GOAL_LOOK,
            interruptible: true,
        },
    ];
    let steps = [
        [true, false, false, false],
        [true, true, false, false],
        [true, true, true, false],
        [true, true, true, true],
        [true, false, false, true],
    ];
    let mut selector = GoalSelector::default();
    assert_eq!(reference.goal_trace.len(), steps.len() + 2);
    for (step, expected) in steps.into_iter().zip(&reference.goal_trace) {
        let enabled = |goal| match goal {
            MobGoal::RandomStroll => step[0],
            MobGoal::TemptAndBreed => step[1],
            MobGoal::Panic => step[2],
            MobGoal::EndermanAnger => step[3],
            _ => false,
        };
        selector.update(&definitions, enabled, enabled);
        let mut actual: Vec<_> = [
            (MobGoal::RandomStroll, "stroll"),
            (MobGoal::TemptAndBreed, "tempt"),
            (MobGoal::Panic, "panic"),
            (MobGoal::EndermanAnger, "look"),
        ]
        .into_iter()
        .filter_map(|(goal, name)| selector.is_running(goal).then_some(name.to_owned()))
        .collect();
        actual.sort();
        assert_eq!(&actual, expected);
    }
    let last_enabled = |goal| matches!(goal, MobGoal::RandomStroll | MobGoal::EndermanAnger);
    for (enabled, expected) in [false, true]
        .into_iter()
        .zip(&reference.goal_trace[steps.len()..])
    {
        selector.set_control_enabled(GOAL_MOVE, enabled);
        selector.update(&definitions, last_enabled, last_enabled);
        let mut actual: Vec<_> = [
            (MobGoal::RandomStroll, "stroll"),
            (MobGoal::EndermanAnger, "look"),
        ]
        .into_iter()
        .filter_map(|(goal, name)| selector.is_running(goal).then_some(name.to_owned()))
        .collect();
        actual.sort();
        assert_eq!(&actual, expected);
    }
}

fn collect_jars(dir: &Path, entries: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read Minecraft dependencies") {
        let path = entry.expect("read Minecraft dependency entry").path();
        if path.is_dir() {
            collect_jars(&path, entries);
        } else if path.extension().is_some_and(|ext| ext == "jar") {
            entries.push(path);
        }
    }
}

fn reference() -> Option<&'static Reference> {
    static REFERENCE: OnceLock<Option<Reference>> = OnceLock::new();
    REFERENCE
        .get_or_init(|| {
            let root = Path::new(env!("CARGO_MANIFEST_DIR"));
            let cache = root.join("Paper/paper-server/.gradle/caches/paperweight");
            let jar = cache.join("taskCache/codebook-minecraft.jar");
            let libraries = cache.join("jars/minecraft");
            let resources = cache.join("mache/base/resources");
            if !jar.is_file() || !libraries.is_dir() || !resources.is_dir() {
                assert!(
                    std::env::var_os("ZCRAFT_REQUIRE_PAPER").is_none(),
                    "Incomplete Paper reference artifacts in {}",
                    cache.display()
                );
                eprintln!("Skipping module comparisons (Paper reference artifacts missing)");
                return None;
            }
            let mut classpath = vec![jar, resources];
            collect_jars(&libraries, &mut classpath);
            let classpath = std::env::join_paths(classpath).expect("Minecraft classpath");
            let java = std::env::var_os("JAVA_HOME").map_or_else(
                || PathBuf::from("java"),
                |home| PathBuf::from(home).join("bin/java"),
            );
            let output = Command::new(java)
                .args(["--class-path"])
                .arg(classpath)
                .arg(root.join("tools/ModuleBehaviorReference.java"))
                .arg(root.join(FIXTURE))
                .output()
                .expect("run the reference driver with JDK 25");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "Paper reference driver failed:\n{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let json = stdout
                .lines()
                .find_map(|line| line.split_once("ZCRAFT_REFERENCE ").map(|(_, json)| json))
                .unwrap_or_else(|| panic!("Missing reference results in:\n{stdout}"));
            Some(serde_json::from_str(json).expect("decode reference results"))
        })
        .as_ref()
}

fn scenarios() -> Scenarios {
    serde_json::from_str(include_str!("fixtures/paper_module_behavior.json"))
        .expect("read scenarios")
}

#[test]
fn tool_block_transforms_match_reference() {
    let Some(reference) = reference() else {
        return;
    };
    let scenarios = scenarios().transforms;
    assert_eq!(reference.transforms.len(), scenarios.len());
    let regs = GameRegistries::global();
    let table = BlockStateTable::global();
    let pack = BlockTransformerPack::global();

    for (scenario, expected) in scenarios.iter().zip(&reference.transforms) {
        let current_name = format!("minecraft:{}", scenario.block);
        let above_name = format!("minecraft:{}", scenario.above);
        let current_state = match &scenario.axis {
            Some(axis) => table.state_id(&current_name, &[("axis".to_owned(), axis.clone())]),
            None => regs.block_state_id(&current_name),
        }
        .expect("scenario block state");
        let context = TransformContext {
            current_state,
            current_name: &current_name,
            current_props: &table.properties(current_state),
            above_state: regs.block_state_id(&above_name).expect("block above"),
            above_name: &above_name,
            clicked_face: &scenario.face,
        };
        let tool = format!("minecraft:iron_{}", scenario.tool);
        let result = apply_transformer(
            pack.for_tool(&tool).expect("scenario tool"),
            &context,
            TagRegistry::global(),
        )
        .map(|(state, damage)| TransformResult { state, damage });
        assert_eq!(&result, expected, "{}", scenario.name);
    }
}

#[test]
fn placement_states_match_reference() {
    let Some(reference) = reference() else {
        return;
    };
    let scenarios = scenarios().placements;
    assert_eq!(scenarios.len(), reference.placements.len());
    let regs = GameRegistries::global();
    let table = BlockStateTable::global();
    for (scenario, expected) in scenarios.iter().zip(&reference.placements) {
        let block = format!("minecraft:{}", scenario.block);
        let existing = format!("minecraft:{}", scenario.existing);
        let existing_state = regs.block_state_id(&existing).unwrap();
        let face = match scenario.face.as_str() {
            "up" => Direction::Up,
            "down" => Direction::Down,
            "north" => Direction::North,
            "south" => Direction::South,
            "east" => Direction::East,
            "west" => Direction::West,
            face => panic!("Unknown clicked face {face}"),
        };
        let replace = can_be_replaced(existing_state, &block, face, scenario.click_y, true);
        assert_eq!(replace, expected.replace_clicked, "{}", scenario.name);
        let state = resolve_placement_state(&BlockPlacementContext {
            block_name: &block,
            default_state: regs.block_state_id(&block).unwrap(),
            clicked_face: face,
            click_y: scenario.click_y,
            player_yaw: scenario.yaw,
            in_water: replace && scenario.existing == "water",
            merge_double: replace
                && is_slab_merge(existing_state, &block, face, scenario.click_y, true),
            replace_clicked: replace,
            target_state: if replace { existing_state } else { 0 },
            neighbor_states: &[],
        });
        assert_eq!(
            state,
            expected.state,
            "{}: Rust properties {:?}, expected {:?}",
            scenario.name,
            table.properties(state),
            table.properties(expected.state)
        );
    }
}

#[test]
fn mining_progress_matches_reference() {
    let Some(reference) = reference() else {
        return;
    };
    let scenarios = scenarios().mining;
    assert_eq!(scenarios.len(), reference.mining.len());
    let regs = GameRegistries::global();
    for (scenario, expected) in scenarios.iter().zip(&reference.mining) {
        let block = format!("minecraft:{}", scenario.block);
        let item = scenario
            .tool
            .as_ref()
            .map_or_else(ItemStack::empty, |tool| {
                ItemStack::from_name(&format!("minecraft:{tool}"), 1).expect("scenario tool")
            });
        let result = calc_destroy_progress(
            regs.block_state_id(&block).unwrap(),
            &block,
            &item,
            !scenario.airborne,
            scenario.underwater,
            false,
            scenario.haste,
            scenario.fatigue,
        );
        assert_eq!(
            result.can_harvest, expected.can_harvest,
            "{}",
            scenario.name
        );
        assert!(
            (result.delta_per_tick - expected.delta).abs() <= 1e-7,
            "{}: destroy progress {}, expected {}",
            scenario.name,
            result.delta_per_tick,
            expected.delta
        );
    }
}

#[tokio::test]
async fn hopper_pushes_match_reference() {
    let Some(reference) = reference() else {
        return;
    };
    let scenarios = scenarios().hopper_pushes;
    assert_eq!(reference.hopper_pushes.len(), scenarios.len());

    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let (shutdown, _) = watch::channel(false);
    let (mut level, _) = ServerLevel::new(
        Arc::clone(&chunks),
        Arc::new(TickMetrics::default()),
        Arc::new(AtomicI32::new(100)),
        shutdown,
    );
    let regs = GameRegistries::global();
    let hopper_state = regs.block_state_id("minecraft:hopper").unwrap();
    let chest_state = regs.block_state_id("minecraft:chest").unwrap();
    let cobblestone = ItemStack::from_name("minecraft:cobblestone", 1).unwrap();

    for (scenario, expected) in scenarios.iter().zip(&reference.hopper_pushes) {
        let hopper = BlockPos::new(0, -47, 0);
        let chest = hopper.offset(0, -1, 0);
        level.set_world_block(hopper, hopper_state).await;
        level.set_world_block(chest, chest_state).await;
        let chunk = chunks.get_or_load_chunk(hopper.chunk_pos()).await.unwrap();
        {
            let mut chunk = chunk.write().unwrap();
            let mut items = std::array::from_fn(|_| ItemStack::default());
            items[0] =
                ItemStack::from_name("minecraft:cobblestone", scenario.source_count).unwrap();
            chunk.set_block_entity(hopper, BlockEntity::Hopper { items });
            let items = scenario
                .destination
                .iter()
                .copied()
                .enumerate()
                .filter(|&(_, count)| count != 0)
                .map(|(slot, count)| {
                    (
                        slot as u8,
                        ItemStack::from_name("minecraft:cobblestone", count).unwrap(),
                    )
                })
                .collect();
            chunk.set_block_entity(chest, BlockEntity::Chest { items });
        }

        for _ in 0..8 {
            level.tick().await;
        }

        let chunk = chunk.read().unwrap();
        let Some(BlockEntity::Hopper { items: source }) = chunk.block_entity(hopper) else {
            panic!("Missing hopper for {}", scenario.name);
        };
        let Some(BlockEntity::Chest { items: destination }) = chunk.block_entity(chest) else {
            panic!("Missing chest for {}", scenario.name);
        };
        assert!(
            source[1..].iter().all(ItemStack::is_empty)
                && (source[0].is_empty() || source[0].can_stack_with(&cobblestone))
                && destination.iter().all(|(&slot, stack)| {
                    usize::from(slot) < CHEST_SLOTS && stack.can_stack_with(&cobblestone)
                }),
            "Unexpected item or slot in {}",
            scenario.name
        );
        let result = HopperResult {
            source_count: source[0].count,
            destination: std::array::from_fn(|slot| {
                destination
                    .get(&(slot as u8))
                    .map_or(0, |stack| stack.count)
            }),
        };
        assert_eq!(&result, expected, "{}", scenario.name);
    }
}

#[test]
fn end_progression_matches_reference() {
    use zcraft::core::{ChunkPos, Vec3};
    use zcraft::entity::projectile::EnderEyeFlight;
    use zcraft::world::end_portal::{frame_ring, frame_state, match_ring};
    use zcraft::world::{ChunkGenerator, NoiseChunkGenerator};

    let Some(reference) = reference() else {
        return;
    };
    let reference = &reference.end_progression;
    let dirs = [
        Direction::South,
        Direction::North,
        Direction::East,
        Direction::West,
    ];
    assert_eq!(
        dirs.map(|dir| frame_state(dir, true).unwrap()),
        reference.frame_states
    );
    let inside = BlockPos::new(-1, 50, 15);
    let clicked = inside.offset(0, 0, -1);
    let changed = inside.offset(1, 0, -1);
    let mut blocks: std::collections::HashMap<_, _> = frame_ring(inside)
        .map(|(pos, dir)| (pos, frame_state(dir, true).unwrap()))
        .collect();
    blocks.insert(
        inside.offset(-1, 0, -1),
        GameRegistries::global()
            .block_state_id("minecraft:stone")
            .unwrap(),
    );
    blocks.insert(
        inside,
        GameRegistries::global()
            .block_state_id("minecraft:oak_planks")
            .unwrap(),
    );
    let matches: Vec<_> = [
        reference.frame_states[0],
        0,
        frame_state(Direction::South, false).unwrap(),
        reference.frame_states[1],
    ]
    .into_iter()
    .map(|state| {
        blocks.insert(changed, state);
        match_ring(clicked, |pos| blocks.get(&pos).copied().unwrap_or(0)).is_some()
    })
    .collect();
    assert_eq!(matches, reference.matches);

    let origin = Vec3::new(-18.0, 64.0, -16.0);
    for (target, expected) in [Vec3::new(-18.0, 0.0, -128.0), Vec3::new(-18.0, 0.0, -18.0)]
        .into_iter()
        .zip(&reference.eye_velocities)
    {
        let flight = EnderEyeFlight::new(
            origin,
            target,
            1,
            ItemStack::from_name("minecraft:ender_eye", 1).unwrap(),
        );
        let v = flight.next_velocity(origin, Vec3::ZERO);
        for (actual, expected) in [v.x, v.y, v.z].into_iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-12);
        }
    }

    let datapack = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/vanilla/26.3/data");
    for (&seed, expected) in &reference.rings {
        let generator = NoiseChunkGenerator::new(seed).with_vanilla_density_pipeline(&datapack);
        let actual = generator.stronghold_positions();
        let expected: Vec<_> = expected.iter().map(|&[x, z]| ChunkPos::new(x, z)).collect();
        assert_eq!(
            actual, expected,
            "Paper stronghold ring positions for seed {seed}"
        );
        for origin in [
            BlockPos::ZERO,
            BlockPos::new(-832, 70, -688),
            BlockPos::new(
                (expected[0].x + expected[1].x) * 8 + 8,
                50,
                (expected[0].z + expected[1].z) * 8 + 8,
            ),
        ] {
            let closest = expected
                .iter()
                .min_by_key(|p| {
                    let x = p.x * 16 + 8 - origin.x;
                    let z = p.z * 16 + 8 - origin.z;
                    x * x + z * z
                })
                .unwrap();
            assert_eq!(
                generator.nearest_stronghold(origin),
                Some(BlockPos::new(closest.x * 16, 0, closest.z * 16))
            );
        }
    }
}
