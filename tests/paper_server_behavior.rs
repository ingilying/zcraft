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
