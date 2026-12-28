# Paper 26.3 physics traces

Captured with Java 25 and the local Paper 26.3 bundler (SHA-256
`d71528a1aaa1206b8cf50687fc1fa006b9123aed731316841fe93c0df115561e`).
The source checkout was at `98df9e0251`. The 48 samples cover three ticks for each of sixteen probes.

The driver freezes a fresh flat overworld (seed 42), force-loads chunks (-1,0) through (1,1)
and (64,0), and sets Spigot misc activation range to zero so items tick without
players. All other game rules use the build defaults. Each sample reads Pos,
Motion and OnGround after one tick step. The short trace ends at first landing,
before scheduled water spread. The warp probe gives the item horizontal motion
after teleport so Paper's stationary-item ID-based update cadence cannot affect
the trace. ZCraft applies the equivalent transform directly. Player teleport
acknowledgements are tested separately in known_issues_regression.

The contact probes cover slime restitution, honey side sliding, cobweb and
powder snow drag. A fast item traverses web and snow in that order in one
tick. The next displacement uses snow alone and clears stored velocity.

Two diagonal probes hit corners across the positive and negative chunk seams.
Equal horizontal components resolve X first. A larger Z component resolves Z first.
Other probes include landing on a supported scaffold, rising through its
underside, landing on a lily pad and a waterlogged top slab, and entering powder
snow. After the item snapshots the live driver checks three armor stands
starting at Y 91.2 with vertical velocity -0.4 above powder snow at Y 90.
After one tick the bare stand reaches 90.8, leather boots stop at 91.0,
and boots with an initial fall distance of 8 stop at 90.9. These checks run
separately from the JSON output. Rust tests cover player input and equipment,
tagged mobs, landing damage and the same support heights.

Further live checks run outside the JSON trace. Armor stands with step height
explicitly set to 0.6 climb a bottom slab with 2.5 blocks of headroom and stop
with only 2 blocks. Two other stands start with vertical speed -0.5. The
ladder limits descent to 0.15 and the slime block returns the other stand
from Y 111 to approximately 111.438789 on the second tick. Finally the driver sets a 32-block world border and checks
that a dropped item slides along it. Rust uses the same offsets from the
default border at ±29,999,984.

Run `cargo test --test paper_server_behavior physics` for offline replay.
With an accepted Minecraft EULA and the existing dedicated Paper test environment
(`ZCRAFT_PAPER_SERVER_JAR`, `ZCRAFT_PAPER_EULA_ACCEPTED`), the same command
also samples a live server. To review a reference update, run

```sh
python3 tools/paper_server_behavior.py "$ZCRAFT_PAPER_SERVER_JAR" tests/fixtures/physics/items.json
```

Compare repeated runs and review the first differing tick before updating paper.json.

The fluid scene in `fluids.json` records seven water and lava channels on each tick
from 0 through 62 in the Overworld and Nether, covering source refill, source removal, a waterfall and its
outlet, slow Overworld lava, fast Nether lava, and water replaced by lava. The captured
Paper sequence is `fluids_paper.json`. The live and offline tests also compare
a three-source outlet, a sealed waterlogged slab and equal shortest paths around
a wall after five ticks. Run `cargo test --test paper_server_behavior fluids`.
Partial-block face occlusion, waterlogging and
entity flow forces are covered by `tests/physics_fluid_p3.rs`. Fixed-water item, arrow,
snowball and boat traces there match Paper 26.3 to 1e-5. Capture the reference with

```sh
python3 tools/paper_server_behavior.py "$ZCRAFT_PAPER_SERVER_JAR" tests/fixtures/physics/fluids.json
```

## Living motion

`living.json` seeds nine invulnerable armor stands with fixed initial velocities.
Four cover stone and ice. Three start in still water or lava, including a shallow
lava start that crosses the drag threshold on tick 3. Two use slow falling
and levitation for the entire trace. Invulnerability prevents lava damage from
removing a probe. The replay tests motion only.
`living_paper.json` contains 100 consecutive ticks for each stand. The jump and
diagonal impulse start with velocity already applied. They isolate movement from AI
and combat. Replay with `cargo test --lib living_motion_matches_paper` and compare
the capture with `cargo test --test paper_server_behavior living_reference` in
the dedicated Paper environment described above.

```sh
python3 tools/paper_server_behavior.py "$ZCRAFT_PAPER_SERVER_JAR" tests/fixtures/physics/living.json
```

## Coupled entity dynamics

`dynamics.json` places 11 probes in a single frozen Paper 26.3 world. The
reference was captured from Paper `98df9e0251` with the following command
after accepting the Minecraft EULA in the dedicated server environment.

```sh
python3 tools/paper_server_behavior.py "$ZCRAFT_PAPER_SERVER_JAR" tests/fixtures/physics/dynamics.json
```

`dynamics_paper.json` contains the initial frame followed by 100 single steps.
Each named array holds X, Y, Z, velocity X, Y, Z, on-ground, health (null for
nonliving entities) and a glide flag for the mannequin. A null array means the
wind charge has been removed. Piston values 0, 1 and 2 denote air, a moving
block and stone at the destination. Position and velocity tolerance is 1e-5,
health tolerance is 1e-4, and flags, removal and piston timing must match.

Run `cargo test --test paper_server_behavior dynamics_100_ticks` offline. Set
`ZCRAFT_REQUIRE_PAPER_SERVER=1`, `ZCRAFT_PAPER_SERVER_JAR` and the EULA variable
as described above to run `cargo test --test paper_server_behavior dynamics`
with an independent live capture. The comparison reports the first differing
tick for each probe.

- The pigs use zero movement speed in Paper and no navigation in ZCraft so
  collisions and momentum remain active. NoAI would suppress travel.
- The TNT probe compares the target's damage and impulse. ZCraft triggers a
  radius-two explosion at the measured fuse endpoint after entity travel.
- The glider is an elytra-equipped mannequin. Its positions are input to
  ZCraft's player movement validator. The test derives the horizontal contact
  flag from the sudden stop, checks acceptance and damage, and checks velocity
  only between live and recorded Paper frames. This does not measure a real
  client's prediction.
- ZCraft's unridden horse is a vehicle with no health component. The test
  checks its motion and verifies that Paper reports 20 HP throughout.
