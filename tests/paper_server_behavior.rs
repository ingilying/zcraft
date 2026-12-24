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

fn paper_snapshots(jar: &Path) -> Vec<Snapshot> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = Command::new("python3")
        .arg(root.join("tools/paper_server_behavior.py"))
        .arg(jar)
        .arg(root.join(FIXTURE))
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
    let reference = paper_snapshots(Path::new(&jar));
    assert_eq!(actual.len(), reference.len());
    for (actual, reference) in actual.iter().zip(&reference) {
        assert_eq!(actual, reference, "world snapshot at tick {}", actual.tick);
    }
}
