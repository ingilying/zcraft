# Third-party assets

This directory contains data extracted from **Minecraft: Java Edition 26.3** so that ZCraft can
build and run without downloading the game at runtime or at build time.

- `vanilla/26.3/data/minecraft/**` — verbatim data files (`tags/`, `recipe/`, `loot_table/`,
  `damage_type/`, `dimension_type/`, `structure/`, `worldgen/`, and the Configuration-phase
  synchronized registries) from the official Mojang server distribution
  (`data/minecraft/...`). Unused directories (`advancement`, `villager_trade`, `trade_set`,
  `datapacks`) are not included.
- `generated/*.json` — tables derived from Minecraft 26.3 through the Mojang-mapped Paper
  server jar (`tools/extract_paper_data.py`, `tools/BlockLightDump.java`,
  `tools/BlockStateDump.java`): registry order and block state ID ranges, packet IDs, per-state
  light emission / opacity, and per-state block properties.

## Copyright and license

Minecraft, its data files, and all derived tables in this directory are © Mojang AB and
Microsoft Corporation. They are redistributed here unmodified (or as derived data tables) for
interoperability with vanilla clients and worlds, and remain subject to the
[Minecraft EULA](https://www.minecraft.net/en-us/eula) and Mojang's brand guidelines.

ZCraft is **not** affiliated with, endorsed by, or sponsored by Mojang AB or Microsoft
Corporation. "Minecraft" is a trademark of Mojang AB.

If you are the rights holder and want any of these files removed, open an issue.
