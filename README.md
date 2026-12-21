# ZCraft

A high-performance Minecraft server written in Rust, migrated from [PaperMC/Paper](https://github.com/PaperMC/Paper) (target: Minecraft `26.3`, protocol `777`, world data version `5023`).

## Module Structure

Single-crate layout under `src/`:

- `src/core.rs` — Shared constants, coordinates, identifiers, registries, and data components.
- `src/nbt.rs` — NBT binary & SNBT codecs.
- `src/protocol.rs` — Network framing, compression, encryption, and packet definitions.
- `src/world.rs` — Chunks, block states, lighting, Anvil storage, and worldgen.
- `src/entity.rs` — Entities, physics, items, inventories, and AI.
- `src/server.rs` — Async server runtime, tick loop, connection management, commands, and config.
- `src/api.rs` — Native Rust plugin, event, and command API.

## Vanilla Assets

Vanilla Minecraft 26.3 data (tags, recipes, loot tables, structure templates, worldgen rules,
and the static registry / block state / light tables) lives under `assets/` (see
[`assets/NOTICE.md`](assets/NOTICE.md)) so the server runs without downloading the game.

- `assets/generated/*.json` are turned into Rust statics at build time by `build.rs`.
- `assets/vanilla/26.3/data` is turned into Rust statics under `src/generated/` by
  `cargo run --release --example asset_codegen` (re-run after changing anything under `assets/`).
- At startup the server builds its tag / recipe / loot / damage / structure / worldgen tables
  from those statics; `datapack_dir` in the config switches back to runtime datapack loading.

## Roadmap

- Overall roadmap (Phase 5 – Phase 9): [`docs/ROADMAP.md`](docs/ROADMAP.md)
- Phase 5 executable implementation plan (completed): [`docs/PHASE5_PLAN.md`](docs/PHASE5_PLAN.md)
- Phase 6 executable implementation plan: [`docs/PHASE6_PLAN.md`](docs/PHASE6_PLAN.md)

## Quick Start

```bash
cargo test
cargo run
```
