# Official Minecraft 26.3 data provenance

Dynamic registry data is generated locally at build time from the official
Minecraft Java 26.3 server bundler JAR.

- Official metadata:
  https://piston-meta.mojang.com/v1/packages/daeed026145a189ff7234dcd8ed5b916dc18fa9b/26.3.json
- Official download:
  https://piston-data.mojang.com/v1/objects/33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c/server.jar
- Mojang SHA-1: `33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c`
- Bundler size: `62294556` bytes.
- Inner JAR: `META-INF/versions/26.3/server-26.3.jar`.
- Selected input files: the 32 synchronized registry directories under
  `data/minecraft/` (424 entries) and 773 tag files across the 15 network-safe
  tag registries under `data/minecraft/tags/` in the inner JAR.

Transformations: project network-filtered registries (`worldgen/biome`,
`dimension_type`, `timeline`, and animal variants) to protocol 777's network
codecs, encode JSON as anonymous network NBT, sort registry entries
deterministically, and place `minecraft:plains`, `minecraft:overworld`
(dimension_type), and `minecraft:overworld` (world_clock) at ID zero.

`static_registry_ids.json` is generated from Mojang's official data report:

```sh
python3 build_support/generate_static_registry_ids.py /path/to/server.jar
```

`game_data.json` is generated from the same SHA-1-verified official 26.3 server
bundler (1,286 blocks, 35,723 block states, 1,658 items, 300 block tags, 347
fuels, and craft remainders):

```sh
python3 tools/generate-game-data.py /path/to/server.jar
```
