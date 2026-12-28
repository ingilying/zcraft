//! Full-tick replay of the same terrain and initial motion as the dedicated server.
use super::*;
use std::collections::BTreeMap;
use zcraft::core::Vec3;
use zcraft::entity::{
    ActivationState, GameMode, MobKind, MobNavigation, ProjectileKind, VehicleKind,
};
use zcraft::server::level::{LevelAction, outbound_channel};
use zcraft::world::DIM_OVERWORLD;

type Probe = (String, String, [f64; 3], [f64; 3], String);
#[derive(Deserialize)]
struct Scene {
    ticks: usize,
    blocks: Vec<(Position, Position, String)>,
    probes: Vec<Probe>,
}
#[derive(Deserialize, Debug)]
struct State(f64, f64, f64, f64, f64, f64, bool, Option<f32>, bool);

#[derive(Deserialize, Debug)]
struct Frame {
    piston: u8,
    #[serde(flatten)]
    bodies: BTreeMap<String, Option<State>>,
}
fn vector([x, y, z]: [f64; 3]) -> Vec3 {
    Vec3::new(x, y, z)
}
fn state(name: &str) -> u32 {
    let (base, props) = name.split_once('[').unwrap_or((name, ""));
    let mut id = GameRegistries::global()
        .block_state_id(&format!("minecraft:{base}"))
        .unwrap();
    for prop in props
        .trim_end_matches(']')
        .split(',')
        .filter(|x| !x.is_empty())
    {
        let (key, value) = prop.split_once('=').unwrap();
        id = BlockStateTable::global().with_property(id, key, value);
    }
    id
}

fn captures() -> (Scene, Vec<Frame>) {
    let scene: Scene =
        serde_json::from_str(include_str!("../fixtures/physics/dynamics.json")).unwrap();
    let frames: Vec<Frame> =
        serde_json::from_str(include_str!("../fixtures/physics/dynamics_paper.json")).unwrap();
    assert_eq!(scene.ticks, 100);
    assert_eq!(frames.len(), scene.ticks + 1);
    for (tick, frame) in frames.iter().enumerate() {
        assert_eq!(frame.bodies.len(), scene.probes.len());
        for (tag, _, _, _, _) in &scene.probes {
            assert_eq!(
                frame.bodies[tag].is_none(),
                tag == "gust" && tick >= 3,
                "{tag} tick {tick}"
            );
        }
    }
    (scene, frames)
}

async fn replay(scene: &Scene, frames: &[Frame]) -> Vec<Frame> {
    let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
        SuperflatGenerator::default(),
    )));
    let (mut level, h) = ServerLevel::new(
        chunks,
        Arc::new(TickMetrics::default()),
        Arc::new(AtomicI32::new(100)),
        watch::channel(false).0,
    );
    let (tx, mut rx) = outbound_channel();
    h.send(LevelAction::PlayerJoin {
        entity_id: 1,
        uuid: uuid::Uuid::new_v4(),
        name: "GlideProbe".into(),
        properties: vec![],
        view_distance: 4,
        tx,
    });
    level.tick().await;
    for (lo, hi, name) in &scene.blocks {
        let id = state(name);
        for x in lo[0]..=hi[0] {
            for z in lo[2]..=hi[2] {
                for y in lo[1]..=hi[1] {
                    let pos = BlockPos::new(x, y, z);
                    let handle = level
                        .chunks
                        .get_or_load_chunk(pos.chunk_pos())
                        .await
                        .unwrap();
                    let (lx, _, lz) = pos.section_local();
                    handle
                        .write()
                        .unwrap()
                        .set_block(lx.into(), y, lz.into(), id);
                }
            }
        }
    }
    let mut ids = BTreeMap::new();
    for (tag, kind, start, velocity, nbt) in &scene.probes {
        let pos = vector(*start);
        let v = vector(*velocity);
        let id = match kind.as_str() {
            "pig" => {
                let id = level.spawn_mob(MobKind::Pig, pos).unwrap();
                // Skip navigation, not travel. Paper's movement_speed is set to zero.
                level.entities.remove_one::<MobNavigation>(id).unwrap();
                level.with_living_mut(id, |living| living.health = 10.);
                id
            }
            "mannequin" => {
                // Replay the living entity's recorded positions through the player validator.
                level.set_entity_transform(1, pos, Some(-90.), Some(0.), false);
                // The reference mannequin never regenerates through hunger.
                level.with_living_mut(1, |living| living.food = 10);
                level.with_player_mut(1, |p| {
                    p.pending_teleport_id = None;
                    p.game_mode = GameMode::Survival;
                    p.inventory
                        .set(6, ItemStack::from_name("minecraft:elytra", 1).unwrap());
                    p.fall_flying = true;
                });
                1
            }
            "oak_boat" => level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Boat, pos),
            "minecart" => level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Minecart, pos),
            "horse" => level.spawn_vehicle(DIM_OVERWORLD, VehicleKind::Horse, pos),
            kind => {
                let projectile = match kind {
                    "arrow" => ProjectileKind::Arrow,
                    "trident" => ProjectileKind::Trident,
                    "wind_charge" => ProjectileKind::WindCharge,
                    _ => panic!("unsupported {kind}"),
                };
                level
                    .spawn_projectile_in(DIM_OVERWORLD, 0, projectile, pos, v)
                    .unwrap()
            }
        };
        if let Some(active) = level.entities.query_one_mut::<&mut ActivationState>(id) {
            active.active_until_tick = 200;
        }
        level.set_entity_velocity(id, v);
        level.set_entity_on_ground(id, nbt.contains("OnGround:1b"));
        assert!(ids.insert(tag.clone(), id).is_none());
    }
    level
        .set_world_block(BlockPos::new(1, 80, 14), state("redstone_block"))
        .await;
    let mut results = vec![];
    for (tick, reference) in frames.iter().enumerate() {
        if tick > 0 {
            let g = reference.bodies["glide"].as_ref().unwrap();
            let prev = frames[tick - 1].bodies["glide"].as_ref().unwrap();
            let collision = prev.3 > 0. && g.3 == 0.;
            h.send(LevelAction::PlayerMovePacket {
                entity_id: 1,
                position: Vec3::new(g.0, g.1, g.2),
                yaw: None,
                pitch: None,
                flags: if collision { 2 } else { 0 },
            });
            while rx.try_recv().is_ok() {}
            level.tick().await;
            if tick == 1 {
                // PrimedTnt.explode uses getY(0.0625). Isolate blast from TNT travel.
                level
                    .trigger_explosion(
                        DIM_OVERWORLD,
                        None,
                        Vec3::new(19.5, 80. + f64::from(0.98_f32) * 0.0625, 2.5),
                        2.,
                        false,
                    )
                    .await;
            }
        }
        let mut bodies = BTreeMap::new();
        for (name, &id) in &ids {
            bodies.insert(
                name.clone(),
                level.entity_transform(id).map(|tf| {
                    let p = tf.position;
                    let v = level.entity_velocity(id).unwrap();
                    let flying = level.with_player(id, |p| p.fall_flying).unwrap_or(false);
                    State(
                        p.x,
                        p.y,
                        p.z,
                        v.x,
                        v.y,
                        v.z,
                        tf.on_ground,
                        level.entity_health(id),
                        flying,
                    )
                }),
            );
        }
        let piston = match GameRegistries::global().block_name_static_from_state(
            level.get_world_block_sync(DIM_OVERWORLD, BlockPos::new(4, 80, 14)),
        ) {
            Some("minecraft:air") => 0,
            Some("minecraft:moving_piston") => 1,
            Some("minecraft:stone") => 2,
            other => panic!("unexpected piston {other:?}"),
        };
        results.push(Frame { piston, bodies });
    }
    results
}
fn compare(expected: &[Frame], actual: &[Frame], live: bool) {
    assert_eq!(actual.len(), expected.len());
    let mut failures = BTreeMap::new();
    for (tick, (a, b)) in expected.iter().zip(actual).enumerate() {
        if a.piston != b.piston {
            failures
                .entry("piston")
                .or_insert_with(|| format!("{tick}: {} vs {}", a.piston, b.piston));
        }
        for (name, body) in &a.bodies {
            let other = &b.bodies[name];
            let (Some(x), Some(y)) = (body, other) else {
                assert_eq!(body.is_none(), other.is_none(), "{name} tick {tick}");
                continue;
            };
            let distance = |a: f64, b: f64| (a - b).abs() <= 1e-5;
            let pos = distance(x.0, y.0) && distance(x.1, y.1) && distance(x.2, y.2);
            let vel = distance(x.3, y.3) && distance(x.4, y.4) && distance(x.5, y.5);
            let health = match (x.7, y.7) {
                (Some(a), Some(b)) => (a - b).abs() < 1e-4,
                (None, None) => true,
                // The vehicle-only horse has no LivingStats. Check that the
                // reference never takes damage rather than manufacturing HP.
                (Some(20.), None) if !live && name == "horse" => true,
                _ => false,
            };
            // The glider uses recorded packet positions, not a second
            // server-side flight integrator. Compare velocity only live.
            if !pos || (!vel && (live || name != "glide")) || !health || x.6 != y.6 || x.8 != y.8 {
                failures
                    .entry(name.as_str())
                    .or_insert_with(|| format!("{tick}: {x:?} vs {y:?}"));
            }
        }
    }
    for (name, diff) in &failures {
        eprintln!("{name} first difference tick {diff}");
    }
    assert!(failures.is_empty());
}

#[tokio::test]
async fn dynamics_100_ticks() {
    let (scene, reference) = captures();
    let actual = replay(&scene, &reference).await;
    compare(&reference, &actual, false);
}

#[test]
fn dynamics_live() {
    let Some(jar) = std::env::var_os("ZCRAFT_PAPER_SERVER_JAR") else {
        assert!(
            std::env::var_os("ZCRAFT_REQUIRE_PAPER_SERVER").is_none(),
            "missing dedicated Paper jar"
        );
        eprintln!("Skipping live dynamics comparison (no Paper jar)");
        return;
    };
    let (_, reference) = captures();
    let actual = paper_snapshots::<Frame>(Path::new(&jar), "tests/fixtures/physics/dynamics.json");
    compare(&reference, &actual, true);
}
