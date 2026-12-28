//! Dedicated Paper and in-memory ZCraft world snapshots at fixed tick offsets.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use serde::Deserialize;
use tokio::sync::watch;
use zcraft::core::{BlockPos, BlockStateTable, GameRegistries};
use zcraft::entity::ItemStack;
use zcraft::server::level::ServerLevel;
use zcraft::server::tick::TickMetrics;
use zcraft::world::{BlockEntity, ChunkManager, SuperflatGenerator};

const FIXTURE: &str = "tests/fixtures/paper_server_behavior.json";
type Position = [i32; 3];

#[derive(Deserialize)]
struct Scenario {
    hopper: Position,
    chest: Position,
    power: Position,
    water_corner: Position,
    pool_floor: [Position; 2],
    pool_rim: [Position; 2],
    pool_interior: [Position; 2],
    source_count: u8,
    snapshots: Vec<u64>,
    unlock_after: u64,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Snapshot {
    tick: u64,
    hopper: u8,
    chest: u8,
    water_level: Option<u8>,
}

fn block_pos([x, y, z]: Position) -> BlockPos {
    BlockPos::new(x, y, z)
}

async fn fill(level: &mut ServerLevel, [[x1, y1, z1], [x2, y2, z2]]: [Position; 2], state: u32) {
    for y in y1..=y2 {
        for x in x1..=x2 {
            for z in z1..=z2 {
                level.set_world_block(BlockPos::new(x, y, z), state).await;
            }
        }
    }
}

async fn zcraft_snapshots(scenario: &Scenario) -> Vec<Snapshot> {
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
    let block = |name| GameRegistries::global().block_state_id(name).unwrap();
    let water = block_pos(scenario.water_corner);
    let hopper = block_pos(scenario.hopper);
    let chest = block_pos(scenario.chest);
    let power = block_pos(scenario.power);
    let water_source = block("minecraft:water");
    let stone = block("minecraft:stone");
    fill(&mut level, scenario.pool_floor, stone).await;
    fill(&mut level, scenario.pool_rim, stone).await;
    fill(&mut level, scenario.pool_interior, water_source).await;
    level.set_world_block(water, 0).await;
    level.set_world_block(chest, block("minecraft:chest")).await;
    level
        .set_world_block(hopper, block("minecraft:hopper"))
        .await;
    let chunk = chunks.get_or_load_chunk(hopper.chunk_pos()).await.unwrap();
    {
        let mut chunk = chunk.write().unwrap();
        let Some(BlockEntity::Hopper { items }) = chunk.block_entity_mut(hopper) else {
            panic!("Missing fixture hopper");
        };
        items[0] = ItemStack::from_name("minecraft:cobblestone", scenario.source_count).unwrap();
    }
    level
        .set_world_block(power, block("minecraft:redstone_block"))
        .await;

    let mut snapshots = Vec::new();
    let mut previous = 0;
    for &tick in &scenario.snapshots {
        for _ in previous..tick {
            level.tick().await;
        }
        let water_state = level.get_world_block(water).await;
        let water_level = (water_state != 0).then(|| {
            assert_eq!(
                GameRegistries::global()
                    .block_name_from_state(water_state)
                    .as_deref(),
                Some("minecraft:water"),
                "water corner at tick {tick}"
            );
            BlockStateTable::global()
                .properties(water_state)
                .into_iter()
                .find(|(name, _)| name == "level")
                .expect("water level property")
                .1
                .parse()
                .expect("water level")
        });
        {
            let chunk = chunk.read().unwrap();
            let Some(BlockEntity::Hopper { items: source }) = chunk.block_entity(hopper) else {
                panic!("Missing hopper at tick {tick}");
            };
            let Some(BlockEntity::Chest { items: destination }) = chunk.block_entity(chest) else {
                panic!("Missing chest at tick {tick}");
            };
            snapshots.push(Snapshot {
                tick,
                hopper: source.iter().map(|stack| stack.count).sum(),
                chest: destination.values().map(|stack| stack.count).sum(),
                water_level,
            });
        }
        if tick == scenario.unlock_after {
            level.set_world_block(power, stone).await;
        }
        previous = tick;
    }
    snapshots
}

fn paper_snapshots<T: serde::de::DeserializeOwned>(jar: &Path, fixture: &str) -> Vec<T> {
    // Each reference run boots an entire server. Bound heap and startup contention in CI.
    static SERVER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _server = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = Command::new("python3")
        .arg(root.join("tools/paper_server_behavior.py"))
        .arg(jar)
        .arg(root.join(fixture))
        .output()
        .expect("run the Paper server snapshot driver with Python 3");
    assert!(
        output.status.success(),
        "Paper server snapshot driver failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("decode Paper world snapshots")
}

#[tokio::test]
async fn hopper_lock_and_water_refill_at_fixed_ticks() {
    let scenario: Scenario =
        serde_json::from_str(include_str!("fixtures/paper_server_behavior.json")).unwrap();
    let actual = zcraft_snapshots(&scenario).await;
    assert_eq!(
        actual.last().unwrap().water_level,
        Some(0),
        "ZCraft water corner must refill"
    );
    for snapshot in &actual {
        let pushed = u8::from(snapshot.tick > scenario.unlock_after);
        assert_eq!(
            (snapshot.hopper, snapshot.chest),
            (scenario.source_count - pushed, pushed),
            "ZCraft hopper and chest at tick {}",
            snapshot.tick
        );
    }
    let Some(jar) = std::env::var_os("ZCRAFT_PAPER_SERVER_JAR") else {
        eprintln!("Skipping dedicated Paper comparison (ZCRAFT_PAPER_SERVER_JAR is unset)");
        return;
    };
    let reference = paper_snapshots::<Snapshot>(Path::new(&jar), FIXTURE);
    assert_eq!(actual.len(), reference.len());
    for (actual, reference) in actual.iter().zip(&reference) {
        assert_eq!(actual, reference, "world snapshot at tick {}", actual.tick);
    }
}

mod physics {
    use super::*;
    use std::collections::BTreeMap;
    use zcraft::core::Vec3;
    use zcraft::server::level::{LevelAction, outbound_channel};

    #[derive(Deserialize)]
    struct Scene {
        ticks: u64,
        blocks: Vec<(Position, String, BTreeMap<String, String>)>,
        items: Vec<Item>,
    }

    #[derive(Deserialize)]
    struct Item {
        name: String,
        start: [f64; 3],
        tp: Option<[f64; 3]>,
        #[serde(default)]
        velocity: [f64; 3],
    }

    #[derive(Clone, Debug, Deserialize)]
    struct Sample {
        name: String,
        tick: u64,
        position: [f64; 3],
        velocity: [f64; 3],
        grounded: bool,
    }

    fn matches(a: &Sample, b: &Sample) -> bool {
        a.name == b.name
            && a.tick == b.tick
            && a.grounded == b.grounded
            && a.position
                .iter()
                .chain(&a.velocity)
                .zip(b.position.iter().chain(&b.velocity))
                .all(|(x, y)| (x - y).abs() <= 1e-6)
    }

    fn compare(actual: &[Sample], paper: &[Sample]) {
        assert!(!paper.is_empty());
        assert_eq!(actual.len(), paper.len());
        for (i, (a, b)) in actual.iter().zip(paper).enumerate() {
            if !matches(a, b) {
                let previous = actual[..i].iter().rfind(|s| s.name == a.name);
                panic!(
                    "First divergence at tick {} for {}\nprevious={previous:?}\nactual={a:?}\nPaper={b:?}",
                    b.tick, b.name
                );
            }
        }
    }

    #[test]
    fn detects_velocity_and_ground_changes() {
        let samples: Vec<Sample> =
            serde_json::from_str(include_str!("fixtures/physics/paper.json")).unwrap();
        let original = &samples[0];
        let mut changed = original.clone();
        changed.velocity[1] += 0.001;
        assert!(!matches(original, &changed));
        changed.velocity = original.velocity;
        changed.grounded = !changed.grounded;
        assert!(!matches(original, &changed));
    }

    #[test]
    fn living_reference_matches_dedicated_server() {
        // step_mob is private. Its offline replay lives in mob_physics::tests.
        let Some(jar) = std::env::var_os("ZCRAFT_PAPER_SERVER_JAR") else {
            assert!(
                std::env::var_os("ZCRAFT_REQUIRE_PAPER_SERVER").is_none(),
                "Missing ZCRAFT_PAPER_SERVER_JAR"
            );
            return;
        };
        let reference: Vec<Sample> =
            serde_json::from_str(include_str!("fixtures/physics/living_paper.json")).unwrap();
        let live = paper_snapshots::<Sample>(Path::new(&jar), "tests/fixtures/physics/living.json");
        compare(&live, &reference);
    }

    #[tokio::test]
    async fn item_trajectories() {
        let scene: Scene =
            serde_json::from_str(include_str!("fixtures/physics/items.json")).unwrap();
        let reference: Vec<Sample> =
            serde_json::from_str(include_str!("fixtures/physics/paper.json")).unwrap();
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let (shutdown, _) = watch::channel(false);
        let (mut level, h) = ServerLevel::new(
            chunks,
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(100)),
            shutdown,
        );
        // Maintain activation at both ends of the teleport, without affecting pickups.
        let (tx, _rx) = outbound_channel();
        h.send(LevelAction::PlayerJoin {
            entity_id: 1,
            uuid: uuid::Uuid::nil(),
            name: "Observer".into(),
            properties: Vec::new(),
            view_distance: 1,
            tx,
        });
        level.tick().await;
        level
            .dimensions
            .get_mut(zcraft::world::DIM_OVERWORLD)
            .unwrap()
            .entity_activation
            .items = 2048;
        for (pos, name, props) in scene.blocks {
            let state = BlockStateTable::global()
                .state_id(
                    &format!("minecraft:{name}"),
                    &props.into_iter().collect::<Vec<_>>(),
                )
                .unwrap();
            level.set_world_block(block_pos(pos), state).await;
        }
        let vec = |[x, y, z]: [f64; 3]| Vec3::new(x, y, z);
        let mut ids = Vec::new();
        for item in scene.items {
            let id = level
                .spawn_item_entity(
                    ItemStack::from_name("minecraft:stone", 1).unwrap(),
                    vec(item.start),
                    100,
                )
                .unwrap();
            if let Some(dest) = item.tp {
                assert!(level.set_entity_transform(id, vec(dest), None, None, true));
            }
            assert!(level.set_entity_velocity(id, vec(item.velocity)));
            ids.push((item.name, id));
        }
        let mut actual = Vec::new();
        for tick in 1..=scene.ticks {
            level.tick().await;
            for (name, id) in &ids {
                let tf = level.entity_transform(*id).unwrap();
                let p = tf.position;
                let v = level.entity_velocity(*id).unwrap();
                actual.push(Sample {
                    name: name.clone(),
                    tick,
                    position: [p.x, p.y, p.z],
                    velocity: [v.x, v.y, v.z],
                    grounded: tf.on_ground,
                });
            }
        }
        compare(&actual, &reference);
        if let Some(jar) = std::env::var_os("ZCRAFT_PAPER_SERVER_JAR") {
            let live =
                paper_snapshots::<Sample>(Path::new(&jar), "tests/fixtures/physics/items.json");
            compare(&live, &reference);
        } else {
            assert!(
                std::env::var_os("ZCRAFT_REQUIRE_PAPER_SERVER").is_none(),
                "Missing ZCRAFT_PAPER_SERVER_JAR"
            );
        }
    }
}

mod fluids {
    use super::*;
    use std::collections::BTreeMap;
    use zcraft::core::BlockStateTable;
    use zcraft::server::level::DimensionWorld;
    use zcraft::world::{DIM_THE_NETHER, DimensionTypeDef};

    #[derive(Deserialize)]
    struct Case {
        snapshots: Vec<u64>,
        channels: Vec<Channel>,
        edits: Vec<Edit>,
    }

    #[derive(Deserialize)]
    struct Channel {
        name: String,
        dimension: String,
        from: Position,
        to: Position,
        fluid: String,
        sources: Vec<usize>,
    }

    #[derive(Deserialize)]
    struct Edit {
        after: u64,
        channel: String,
        index: usize,
        block: String,
    }

    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct Snapshot {
        tick: u64,
        levels: BTreeMap<String, Vec<i32>>,
    }

    fn dimension_id(dimension: &str) -> &'static str {
        match dimension {
            "the_nether" => DIM_THE_NETHER,
            "overworld" => zcraft::world::DIM_OVERWORLD,
            other => panic!("unknown fixture dimension {other}"),
        }
    }

    fn state(name: &str) -> u32 {
        GameRegistries::global()
            .block_state_id(&format!("minecraft:{name}"))
            .unwrap_or_else(|| panic!("missing block {name}"))
    }

    async fn read_levels(
        level: &mut ServerLevel,
        cell_map: &BTreeMap<String, (String, Vec<BlockPos>)>,
        fluids: &BTreeMap<String, String>,
    ) -> BTreeMap<String, Vec<i32>> {
        let mut levels = BTreeMap::new();
        for (name, (dimension, cells)) in cell_map {
            let dim = dimension_id(dimension);
            let fluid = &fluids[name];
            let mut row = Vec::with_capacity(cells.len());
            for &pos in cells {
                let block = level.get_world_block_in(dim, pos).await;
                let value = if block == 0 {
                    -1
                } else {
                    let name = GameRegistries::global()
                        .block_name_from_state(block)
                        .unwrap();
                    assert_eq!(name, format!("minecraft:{fluid}"), "at {pos:?}");
                    BlockStateTable::global()
                        .properties(block)
                        .into_iter()
                        .find(|(key, _)| key == "level")
                        .map(|(_, value)| value.parse::<i32>().unwrap())
                        .unwrap_or(0)
                };
                row.push(value);
            }
            levels.insert(name.clone(), row);
        }
        levels
    }

    async fn check_fluid_faces(level: &mut ServerLevel) {
        fill(level, [[1, 169, 1], [12, 171, 7]], state("stone")).await;
        for pos in [[4, 170, 4], [5, 171, 4], [10, 170, 4]] {
            level.set_world_block(block_pos(pos), 0).await;
        }
        for pos in [[4, 171, 4], [3, 171, 4], [4, 171, 3], [4, 171, 5]] {
            level.set_world_block(block_pos(pos), state("water")).await;
        }
        let slab = BlockStateTable::global()
            .state_id_from_str_pairs(
                "minecraft:oak_slab",
                &[("type", "bottom"), ("waterlogged", "true")],
            )
            .unwrap();
        level.set_world_block(BlockPos::new(10, 171, 4), slab).await;
        fill(level, [[1, 180, 1], [13, 180, 13]], state("stone")).await;
        level.set_world_block(BlockPos::new(9, 180, 7), 0).await;
        level
            .set_world_block(BlockPos::new(8, 181, 7), state("stone"))
            .await;
        level
            .set_world_block(BlockPos::new(7, 181, 7), state("water"))
            .await;
        for _ in 0..5 {
            level.tick().await;
        }
        for (pos, expected) in [
            ([5, 171, 4], Some("1")),
            ([4, 170, 4], Some("8")),
            ([10, 170, 4], None),
            ([7, 181, 6], Some("1")),
            ([7, 181, 8], Some("1")),
            ([6, 181, 7], None),
        ] {
            let id = expected.map_or(0, |n| {
                BlockStateTable::global()
                    .state_id_from_str_pairs("minecraft:water", &[("level", n)])
                    .unwrap()
            });
            assert_eq!(
                level.get_world_block(block_pos(pos)).await,
                id,
                "at {pos:?}"
            );
        }
    }

    #[tokio::test]
    async fn fluid_channel_schedules_match_paper() {
        let case: Case =
            serde_json::from_str(include_str!("fixtures/physics/fluids.json")).unwrap();
        let reference: Vec<Snapshot> =
            serde_json::from_str(include_str!("fixtures/physics/fluids_paper.json")).unwrap();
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
        let nether_spawn = zcraft::core::Vec3::new(0.5, 64.0, 0.5);
        level.register_dimension(DimensionWorld {
            id: DIM_THE_NETHER.into(),
            dimension_type: DimensionTypeDef::nether_default(),
            dimension_type_id: 3,
            sea_level: 32,
            is_flat: true,
            spawn_pos: nether_spawn,
            chunks: Arc::new(ChunkManager::in_memory(Arc::new(
                SuperflatGenerator::default(),
            ))),
            entity_activation: Default::default(),
            chunk_unload_delay_secs: 60,
            runtime: Default::default(),
        });
        let mut fluids: BTreeMap<String, String> = BTreeMap::new();
        let stone = state("stone");
        let mut filled = std::collections::BTreeSet::new();
        for channel in &case.channels {
            let dim = dimension_id(&channel.dimension);
            if filled.insert(dim) {
                for y in 159..=164 {
                    for x in 1..=6 {
                        for z in 1..=11 {
                            level
                                .set_world_block_in(dim, BlockPos::new(x, y, z), stone)
                                .await;
                        }
                    }
                }
            }
        }
        for channel in &case.channels {
            let dim = dimension_id(&channel.dimension);
            let air = 0;
            for y in channel.from[1]..=channel.to[1] {
                for x in channel.from[0]..=channel.to[0] {
                    for z in channel.from[2]..=channel.to[2] {
                        level
                            .set_world_block_in(dim, BlockPos::new(x, y, z), air)
                            .await;
                    }
                }
            }
            let fluid = state(&channel.fluid);
            let mut index = 0;
            for x in channel.from[0]..=channel.to[0] {
                for y in channel.from[1]..=channel.to[1] {
                    for z in channel.from[2]..=channel.to[2] {
                        if channel.sources.contains(&index) {
                            level
                                .set_world_block_in(dim, BlockPos::new(x, y, z), fluid)
                                .await;
                        }
                        index += 1;
                    }
                }
            }
            fluids.insert(channel.name.clone(), channel.fluid.clone());
        }
        let cell_map: BTreeMap<String, (String, Vec<BlockPos>)> = case
            .channels
            .iter()
            .map(|c| {
                let cells = (c.from[0]..=c.to[0])
                    .flat_map(|x| {
                        (c.from[1]..=c.to[1]).flat_map(move |y| {
                            (c.from[2]..=c.to[2]).map(move |z| BlockPos::new(x, y, z))
                        })
                    })
                    .collect();
                (c.name.clone(), (c.dimension.clone(), cells))
            })
            .collect();
        let snapshot = |levels: &BTreeMap<String, Vec<i32>>, tick: u64| Snapshot {
            tick,
            levels: levels.clone(),
        };
        let mut actual = Vec::new();
        let mut previous = 0;
        for &tick in &case.snapshots {
            for _ in previous..tick {
                level.tick().await;
            }
            let levels = read_levels(&mut level, &cell_map, &fluids).await;
            actual.push(snapshot(&levels, tick));
            for edit in case.edits.iter().filter(|e| e.after == tick) {
                let (dimension, cells) = &cell_map[&edit.channel];
                let dim = dimension_id(dimension);
                let block = if edit.block == "air" {
                    0
                } else {
                    state(&edit.block)
                };
                level
                    .set_world_block_in(dim, cells[edit.index], block)
                    .await;
                if edit.block != "air" {
                    fluids.insert(edit.channel.clone(), edit.block.clone());
                }
            }
            previous = tick;
        }
        check_fluid_faces(&mut level).await;
        assert_eq!(actual.len(), reference.len());
        for (a, b) in actual.iter().zip(&reference) {
            assert_eq!(a, b, "fluid states at tick {}", b.tick);
        }
        if let Some(jar) = std::env::var_os("ZCRAFT_PAPER_SERVER_JAR") {
            let live: Vec<Snapshot> =
                paper_snapshots(Path::new(&jar), "tests/fixtures/physics/fluids.json");
            assert_eq!(live, reference);
        } else {
            assert!(
                std::env::var_os("ZCRAFT_REQUIRE_PAPER_SERVER").is_none(),
                "Missing ZCRAFT_PAPER_SERVER_JAR"
            );
        }
    }
}

#[path = "paper_server_behavior/dynamics.rs"]
mod dynamics;
