# Configuration Reference (`zcraft.toml`)

ZCraft reads its layered configuration from `zcraft.toml` in the server working directory
(or the path given with `--config <path>` / `--config=<path>`).

- First launch generates a **minimal** `zcraft.toml` (shown below); all omitted keys fall back
  to built-in defaults.
- Missing sections/keys use defaults, and unknown keys are ignored.
- Invalid TOML or failing the `eula.txt` check aborts startup before any port is bound.
- Relative paths (`world_dir`, `datapack_dir`, `vanilla_cache_dir`) resolve from the process
  working directory.

## Minimal generated config

```toml
# ZCraft minimal configuration. Omitted keys use built-in defaults.

[server]
bind_addr = "0.0.0.0:25565"
motd = "ZCraft Rust Server (MC 26.3)"
max_players = 100
online_mode = true
world_dir = "world"
auto_download_vanilla_data = true

[world_defaults]
view_distance = 6
simulation_distance = 6
generator = "noise"
```

The file is only written when `zcraft.toml` does not exist. Edit it or add any of the keys
below; omitted ones keep their defaults.

## `[server]`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `bind_addr` | string (`ip:port`) | `"0.0.0.0:25565"` | Listen address and port. |
| `motd` | string | `"ZCraft Rust Server (MC 26.3)"` | Message shown in the server list. |
| `max_players` | integer | `100` | Maximum concurrent players. |
| `compression_threshold` | integer (bytes) | `256` | Packets at or above this size are zlib-compressed. |
| `online_mode` | boolean | `true` | `true` requires Mojang session auth; `false` allows offline/local LAN logins. |
| `session_server_url` | string | `"https://sessionserver.mojang.com"` | Custom session server (auth + texture lookup). |
| `world_dir` | string | `"world"` | World root containing `level.dat`, `region/`, and player data. |
| `datapack_dir` | string (optional) | unset | Explicit Minecraft datapack `data/` directory (e.g. `assets/vanilla/26.3/data`). |
| `vanilla_cache_dir` | string | `".zcraft/vanilla"` | Cache for downloaded official Mojang `server.jar` and extracted data. |
| `auto_download_vanilla_data` | boolean | `true` | When `datapack_dir` is unset, download/verify official vanilla data at startup; falls back to embedded tables offline. |
| `enforce_op` | boolean | `false` | Require OP permission (from `ops`) for admin commands. |
| `ops` | array of strings | `[]` | Player names granted OP when `enforce_op = true`. |
| `pause_when_empty_seconds` | integer (seconds) | `60` | Autosave and pause world ticking after this idle period with no players; `0` disables. |

## `[world_defaults]`

Applies to every dimension unless overridden under `[worlds."<dimension>"]`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `view_distance` | integer (chunks) | `6` | Chunk view/send radius per player. |
| `simulation_distance` | integer (chunks) | `6` | Simulation distance advertised to clients in the Login packet. |
| `generator` | string | `"noise"` | `"noise"` (vanilla overworld/nether/end), `"superflat"`, or `"void"`. |
| `seed` | integer (optional) | unset | World seed. When omitted, a random seed is generated for new worlds and stored in `level.dat`. |
| `player_movement_check` | boolean | `true` | Check player speed in all modes, including gliding. Disabling this leaves vehicle checks, collision rules, unloaded chunk protection and the 128-block packet limit in place. |
| `elytra_movement_check` | boolean | `true` | Check gliding speed when `player_movement_check` is enabled. |
| `prevent_moving_into_unloaded_chunks` | boolean | `false` | Reject horizontal player moves and vehicle moves when the swept box plus a three-block margin reaches unloaded chunks. Also checks the rider. Server teleports bypass this check. |
| `chunk_unload_delay_secs` | integer (seconds) | `10` | Grace period after a player leaves the chunk loading area. The next 20-tick sweep unloads eligible chunks. Set this to 60 to retain the old delay. |
| `max_path_searches_per_tick` | nonnegative integer | `24` | Maximum A* searches started per simulation tick in each dimension actor. |
| `max_stroll_starts_per_tick` | nonnegative integer | `160` | Maximum new random stroll destinations chosen per simulation tick in each dimension actor. |

Each limit applies independently. Zero suspends new requests of that kind. Mobs still
update combat, timers and movement along valid existing paths. A mob waiting for a
new path can pause until a slot becomes available. The oldest requests get priority
on the next simulation tick if the mob still needs the work. Each A* search retains
its 512-node limit. Search costs vary with terrain, so tick duration can still vary.

### `[world_defaults.anti_xray]`

Paper-style Anti-Xray (`io.papermc.paper.antixray`). Hidden blocks are masked only in outgoing
chunk packets; world state is unchanged.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `enabled` | boolean | `false` | Enable Anti-Xray for the dimension. |
| `mode` | string | `"hide"` (inactive while `enabled = false`) | `"off"`, `"hide"`, or `"obfuscate"`. |
| `max_y` | integer | `64` | Highest Y still masked; rounded down to a section boundary like Paper. |
| `update_radius` | integer | `2` | Radius around a broken block whose hidden blocks are revealed; `0` disables reveal updates. |
| `hidden_blocks` | array of strings | Common ores plus `minecraft:chest`, `minecraft:ender_chest`, `minecraft:mossy_cobblestone`, `minecraft:obsidian`, `minecraft:clay`, raw ore blocks, etc. | Block ids to mask. |
| `replacement_blocks` | array of strings | `["minecraft:stone", "minecraft:oak_planks", "minecraft:deepslate"]` | Fake block palette used in `obfuscate` mode. |

### `[world_defaults.entity_activation_range]`

Entity Activation Range (EAR) tuning.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `monsters` | integer (blocks) | `32` | Activation distance for hostile mobs. |
| `animals` | integer (blocks) | `32` | Activation distance for passive animals. |
| `misc` | integer (blocks) | `16` | Activation distance for other entities. |
| `items` | integer (blocks) | `16` | Activation distance for dropped items. |
| `max_entities_per_chunk` | integer | `0` | Hard cap on non-player entities per chunk; `0` disables the cap. |

## `[worlds."<dimension>"]` (per-dimension overrides)

Sparse overrides keyed by canonical dimension id:
`"minecraft:overworld"`, `"minecraft:the_nether"`, `"minecraft:the_end"`.

Any key may be omitted; omitted keys inherit from `[world_defaults]`. Supported keys:
`view_distance`, `simulation_distance`, `generator`, `seed`, `chunk_unload_delay_secs`, `prevent_moving_into_unloaded_chunks`,
`player_movement_check`, `elytra_movement_check`, `max_path_searches_per_tick`, `max_stroll_starts_per_tick`, `anti_xray`, `entity_activation_range`.

```toml
[worlds."minecraft:the_nether"]
view_distance = 5
generator = "void"

[worlds."minecraft:the_nether".anti_xray]
enabled = false

[worlds."minecraft:the_end".entity_activation_range]
monsters = 16
```

Merge rules: each set override replaces the corresponding `[world_defaults]` value; nested
tables such as `anti_xray` and `entity_activation_range` replace the whole table (specify all
desired sub-keys).

## Full example

```toml
[server]
bind_addr = "0.0.0.0:25565"
motd = "ZCraft Rust Server (MC 26.3)"
max_players = 100
compression_threshold = 256
online_mode = true
world_dir = "world"
vanilla_cache_dir = ".zcraft/vanilla"
auto_download_vanilla_data = true
enforce_op = true
ops = ["Alice"]
pause_when_empty_seconds = 60

[world_defaults]
view_distance = 8
simulation_distance = 6
generator = "noise"
seed = 123456789
chunk_unload_delay_secs = 10
player_movement_check = true
elytra_movement_check = true
prevent_moving_into_unloaded_chunks = false
max_path_searches_per_tick = 24
max_stroll_starts_per_tick = 160

[world_defaults.anti_xray]
enabled = true
mode = "obfuscate"
max_y = 48
update_radius = 2
hidden_blocks = ["minecraft:diamond_ore", "minecraft:deepslate_diamond_ore", "minecraft:chest"]
replacement_blocks = ["minecraft:stone", "minecraft:deepslate"]

[world_defaults.entity_activation_range]
monsters = 32
animals = 32
misc = 16
items = 16
max_entities_per_chunk = 0

[worlds."minecraft:the_nether"]
view_distance = 5

[worlds."minecraft:the_nether".anti_xray]
enabled = false
```

## Related startup files

- `eula.txt` — must exist with `eula=true` (EULA confirmation); generated with `eula=false`
  on first launch if missing.
- `RUST_LOG` — optional tracing filter (e.g. `RUST_LOG=debug`).
