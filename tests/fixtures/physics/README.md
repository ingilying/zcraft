# Paper 26.3 item traces

Captured with Java 25 and the local Paper 26.3 bundler (SHA-256
`d71528a1aaa1206b8cf50687fc1fa006b9123aed731316841fe93c0df115561e`).
The source checkout was at `98df9e0251`. Two independent launches produced identical JSON for all 27 samples.

The driver freezes a fresh flat overworld (seed 42), force-loads chunks (0,0)
and (64,0), and sets Spigot misc activation range to zero so items tick without
players. All other game rules use the build defaults. Each sample reads Pos,
Motion and OnGround after one tick step. The short trace ends at first landing,
before scheduled water spread. The warp probe gives the item horizontal motion
after teleport so Paper's stationary-item ID-based update cadence cannot affect
the trace. ZCraft applies the equivalent transform directly. Player teleport
acknowledgements are tested separately in known_issues_regression.

The nine probes include landing on a supported scaffold, rising through its
underside, landing on a lily pad and a waterlogged top slab, and entering powder
snow. These are item traces. Leather boots, sneaking and high fall distances
are exercised separately by Rust tests against the Paper block rules.

Run `cargo test --test paper_server_behavior physics` for offline replay.
With an accepted Minecraft EULA and the existing dedicated Paper test environment
(`ZCRAFT_PAPER_SERVER_JAR`, `ZCRAFT_PAPER_EULA_ACCEPTED`), the same command
also samples a live server. To review a reference update, run

```sh
python3 tools/paper_server_behavior.py "$ZCRAFT_PAPER_SERVER_JAR" tests/fixtures/physics/items.json
```

Compare repeated runs and review the first differing tick before updating paper.json.
