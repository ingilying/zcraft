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

## Migration Plan

See [`docs/MIGRATION_PLAN.md`](docs/MIGRATION_PLAN.md).

## Quick Start

```bash
cargo test
cargo run
```
