# ZCraft

A high-performance, pure safe Rust (`#![forbid(unsafe_code)]`) Minecraft: Java Edition server, inspired by [PaperMC/Paper](https://github.com/PaperMC/Paper).

- **Target Minecraft Version**: `26.3` (Protocol `777`, World DataVersion `5023`)
- **Current Release**: `0.0.1` (Early Preview)
- **License**: GNU General Public License v3.0 ([`LICENSE`](LICENSE))

---

## Quick Start (Release Binary)

1. Download the archive for your platform (`Linux x86_64`, `macOS ARM64`, or `Windows x86_64`) from [GitHub Releases](../../releases) and extract it into an empty directory.
2. Run the server binary:
   ```bash
   ./zcraft
   # Or specify a custom config path:
   ./zcraft --config=/path/to/zcraft.toml
   # Print version & target protocol:
   ./zcraft --version
   ```
3. On first launch ZCraft creates `eula.txt` with `eula=false` and exits; review the [Minecraft EULA](https://aka.ms/MinecraftEULA), set `eula=true`, and start again. It then generates a default `zcraft.toml`, automatically downloads and verifies Mojang's official MC `26.3` `server.jar` data into `.zcraft/vanilla` (`auto_download_vanilla_data = true`), and seamlessly falls back to compile-time embedded vanilla tables if offline.
4. Stop the server gracefully with `stop` in the terminal or `Ctrl+C` so dirty chunks, `level.dat`, and player data are flushed to disk.

### Common `zcraft.toml` Settings

Full reference: [`docs/CONFIG.md`](docs/CONFIG.md).

```toml
[server]
bind_addr = "0.0.0.0:25565"
motd = "ZCraft Rust Server (MC 26.3)"
max_players = 100
online_mode = true          # Set false for offline / local LAN testing
world_dir = "world"
auto_download_vanilla_data = true
enforce_op = false          # Set true to restrict admin commands to `ops`
ops = ["YourName"]

[world_defaults]
view_distance = 6
simulation_distance = 6
generator = "noise"         # "noise" | "superflat" | "void"
seed = 0                    # omit to auto-generate a random seed
```

> **Note**: Terminal console currently supports `help`, `tps`, and `stop`. In-game commands (`/tp`, `/gamemode`, `/dimension`, `/time`, `/summon`, `/setblock`, `/save-all`, `/stop`) can be run by players with OP permission.

---

## What Works in `0.0.1`

- **Protocol & Networking**: MC `26.3` (Protocol `777`) Handshake / Status / Login (online Mojang auth + AES-128-CFB8 encryption + Zlib compression) / Configuration / Play; `Bytes` zero-copy broadcast, split reader/writer framing, `VecDelta` delta movement & `BundleDelimiter` batching.
- **Multi-Core World Engine**: Moonrise-inspired chunk ticket state machine, synchronous `TickChunkCache`, `SpatialEntityTracker`, multi-dimension `DimensionActor` (`overworld`, `the_nether`, `the_end`), and Folia-style same-dimension `RegionScheduler`.
- **Vanilla Worldgen & Lighting**: Starlight-style dual-channel SkyLight + BlockLight, 6D multi-noise 67-biome `ClimateRTree`, flat-arena `DensityFunction` 3D terrain + `Aquifer` + `MaterialRule`, Jigsaw structures, bidirectional Anvil `.mca` / `level.dat` / `playerdata/<uuid>.dat` persistence, and Paper-style Anti-Xray & Entity Activation Range (EAR).
- **Survival Gameplay**: Mining & context placement, 2×2 / 3×3 crafting, chests, furnaces, enchanting, anvil, brewing stand, stonecutter, smithing table, grindstone, ender chest / shulker / barrel / beacon, environmental damage (drowning, fire/lava, void, suffocation, freezing), beds & respawn anchors, elytra gliding, random ticks, falling blocks, weather & fishing, fluid recession & 3D redstone (pistons, comparators, observers, dispensers, TNT), experience orbs & Mending, villager trading, boats / minecarts / horses / taming, natural mob spawning, and the Ender Dragon boss fight.

### Known Limitations (`0.0.1`)

- Proxy forwarding (Velocity Modern Forwarding / BungeeCord / HAProxy PROXY v2), Source RCON, Prometheus `/metrics`, and `ops.json` / `whitelist.json` / `banned-*.json` are scheduled for **Phase 9** ([`docs/PHASE9_PLAN.md`](docs/PHASE9_PLAN.md)).
- Dynamic plugin loading (Cargo Workspace SDK & WASM sandbox plugins) is scheduled for **Phase 10**.

---

## Building from Source

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo run --release
```

### Module Structure

Single-crate DAG under `src/`:

- `src/core/` — Shared constants, math, identifiers, registries, tags, block states, and gameplay tables.
- `src/nbt/` — Binary NBT & SNBT codecs.
- `src/protocol/` — MC `26.3` framing, encryption, `ItemStack` components, `SynchedEntityData`, and packets.
- `src/entity/` — Entities, physics, inventory/menus, combat, hunger, enchanting, projectiles, AI, and dragon.
- `src/world/` — Chunks, Starlight lighting, Anvil `.mca`, tickets, `TickChunkCache`, 3D worldgen, Jigsaw, recipes, and loot tables.
- `src/api/` — Synchronous priority `EventBus` and gameplay events.
- `src/server/` — Async TCP connections, multi-dimension actors, region scheduler, commands, and `zcraft.toml` config.

## Vanilla Assets

Vanilla Minecraft `26.3` data lives under `assets/` (see [`assets/NOTICE.md`](assets/NOTICE.md)) and is compiled into the binary at build time (`build.rs` + `src/generated/`) so standalone releases run with zero external dependencies.

## Roadmap

- Overall roadmap: [`docs/ROADMAP.md`](docs/ROADMAP.md)
- Phase 5–8 & Protocol Parity plans: [`docs/PHASE5_PLAN.md`](docs/PHASE5_PLAN.md), [`docs/PHASE6_PLAN.md`](docs/PHASE6_PLAN.md), [`docs/PHASE7_PLAN.md`](docs/PHASE7_PLAN.md), [`docs/PROTOCOL_PARITY_PLAN.md`](docs/PROTOCOL_PARITY_PLAN.md), [`docs/PHASE8_PLAN.md`](docs/PHASE8_PLAN.md)
- Upcoming Phase 9 (Proxy, RCON, Observability & Security): [`docs/PHASE9_PLAN.md`](docs/PHASE9_PLAN.md)
