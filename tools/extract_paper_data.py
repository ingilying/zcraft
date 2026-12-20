#!/usr/bin/env python3
"""Extracts static Minecraft 26.3 / Protocol 777 data from the local Paper source tree.

Outputs JSON files under `assets/generated/`:
  - version.json: Minecraft version, protocol version, world data version, pack versions
  - packets.json: Exact sequential packet IDs for all 5 protocol states (serverbound & clientbound)
  - registries.json: Entity types (exact registration order), blocks, items, and biomes
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAPER_MC_JAVA = ROOT / "Paper/paper-server/src/minecraft/java/net/minecraft"
PAPER_MC_RES = ROOT / "Paper/paper-server/src/minecraft/resources"
PAPER_BASE_DATA = (
    ROOT
    / "Paper/paper-server/.gradle/caches/paperweight/mache/base/resources/data/minecraft"
)
PAPER_SERVER_JAR = (
    ROOT
    / "Paper/paper-server/.gradle/caches/paperweight/taskCache/downloadServerJar.jar"
)
PAPER_API_KEYS = (
    ROOT / "Paper/paper-api/src/generated/java/io/papermc/paper/registry/keys"
)
OUT_DIR = ROOT / "assets/generated"

# Matches `RegistryDataLoader.SYNCHRONIZED_REGISTRIES` in MC 26.3.
SYNCHRONIZED_REGISTRIES = [
    "worldgen/biome",
    "chat_type",
    "trim_pattern",
    "trim_material",
    "wolf_variant",
    "wolf_sound_variant",
    "pig_variant",
    "pig_sound_variant",
    "frog_variant",
    "cat_variant",
    "cat_sound_variant",
    "cow_sound_variant",
    "cow_variant",
    "chicken_sound_variant",
    "chicken_variant",
    "zombie_nautilus_variant",
    "painting_variant",
    "sulfur_cube_archetype",
    "dimension_type",
    "damage_type",
    "banner_pattern",
    "enchantment",
    "jukebox_song",
    "instrument",
    "test_environment",
    "test_instance",
    "dialog",
    "world_clock",
    "timeline",
    "decorated_pot_pattern",
    "block_transformer",
    "block_state_provider",
]

PACKET_TYPE_RE = re.compile(
    r'public\s+static\s+final\s+PacketType<[^>]+>\s+(\w+)\s*=\s*create(?:Clientbound|Serverbound)\(\s*"([^"]+)"\s*\)',
    re.MULTILINE,
)

PROTOCOL_FILES = [
    ("handshake", "network/protocol/handshake/HandshakeProtocols.java"),
    ("status", "network/protocol/status/StatusProtocols.java"),
    ("login", "network/protocol/login/LoginProtocols.java"),
    ("configuration", "network/protocol/configuration/ConfigurationProtocols.java"),
    ("play", "network/protocol/game/GameProtocols.java"),
]

SECTION_RE = re.compile(
    r'ProtocolInfoBuilder\.(?:context)?(serverbound|clientbound)Protocol\s*\(',
    re.IGNORECASE,
)
OP_RE = re.compile(r'\.(addPacket|withBundlePacket)\s*\(\s*(\w+)\.(\w+)')

ENTITY_ID_RE = re.compile(
    r'public\s+static\s+final\s+ResourceKey<EntityType<\?>>\s+(\w+)\s*=\s*create\(\s*"([^"]+)"\s*\)'
)
ENTITY_REG_RE = re.compile(r'register\(\s*EntityTypeIds\.(\w+)')
PAPER_KEY_RE = re.compile(r'create\(key\("([^"]+)"\)\)')


def parse_packet_types() -> dict[tuple[str, str], str]:
    """Maps (ClassName, CONSTANT_NAME) -> 'minecraft:<path>'."""
    mapping: dict[tuple[str, str], str] = {}
    proto_root = PAPER_MC_JAVA / "network/protocol"
    for path in sorted(proto_root.rglob("*PacketTypes.java")):
        cls_name = path.stem
        text = path.read_text(encoding="utf-8")
        for const_name, packet_path in PACKET_TYPE_RE.findall(text):
            mapping[(cls_name, const_name)] = f"minecraft:{packet_path}"
    return mapping


def parse_protocols(
    packet_types: dict[tuple[str, str], str],
) -> dict[str, dict[str, list[dict]]]:
    result: dict[str, dict[str, list[dict]]] = {}

    for state, rel_path in PROTOCOL_FILES:
        text = (PAPER_MC_JAVA / rel_path).read_text(encoding="utf-8")
        matches = list(SECTION_RE.finditer(text))
        state_entry: dict[str, list[dict]] = {"serverbound": [], "clientbound": []}

        for idx, m in enumerate(matches):
            direction = m.group(1).lower()
            start = m.end()
            end = matches[idx + 1].start() if idx + 1 < len(matches) else len(text)
            chunk = text[start:end]

            packets = []
            for pkt_id, (op, cls_name, const_name) in enumerate(OP_RE.findall(chunk)):
                # ProtocolInfoBuilder.withBundlePacket registers the delimiter packet
                # (CLIENTBOUND_BUNDLE_DELIMITER) into the codec list, not CLIENTBOUND_BUNDLE.
                resolved_const = const_name
                if op == "withBundlePacket" and const_name == "CLIENTBOUND_BUNDLE":
                    resolved_const = "CLIENTBOUND_BUNDLE_DELIMITER"

                identifier = packet_types.get((cls_name, resolved_const))
                if identifier is None:
                    raise KeyError(
                        f"Unknown packet type {cls_name}.{resolved_const} in {rel_path}"
                    )
                packets.append(
                    {
                        "id": pkt_id,
                        "identifier": identifier,
                        "java_const": f"{cls_name}.{resolved_const}",
                    }
                )
            state_entry[direction] = packets

        result[state] = state_entry

    return result


def parse_entity_types() -> list[str]:
    """Extracts all entity types in exact MC 26.3 registration order."""
    ids_text = (PAPER_MC_JAVA / "world/entity/EntityTypeIds.java").read_text(
        encoding="utf-8"
    )
    id_map = dict(ENTITY_ID_RE.findall(ids_text))

    types_text = (PAPER_MC_JAVA / "world/entity/EntityTypes.java").read_text(
        encoding="utf-8"
    )
    ordered = []
    for const_name in ENTITY_REG_RE.findall(types_text):
        path = id_map.get(const_name)
        if path is None:
            raise KeyError(f"Unknown EntityTypeIds.{const_name}")
        ordered.append(f"minecraft:{path}")
    return ordered


def parse_paper_key_list(filename: str, pinned_front: list[str]) -> list[str]:
    """Extracts all vanilla keys from a Paper generated `*Keys.java` file."""
    text = (PAPER_API_KEYS / filename).read_text(encoding="utf-8")
    raw = [f"minecraft:{k}" for k in PAPER_KEY_RE.findall(text)]
    seen = set()
    ordered = []
    for key in pinned_front:
        if key in raw and key not in seen:
            ordered.append(key)
            seen.add(key)
    for key in raw:
        if key not in seen:
            ordered.append(key)
            seen.add(key)
    return ordered


def ensure_vanilla_reports(reports_dir: Path | None) -> Path:
    if reports_dir is not None and (reports_dir / "blocks.json").exists():
        return reports_dir
    if not PAPER_SERVER_JAR.exists():
        raise SystemExit(f"Vanilla server jar not found: {PAPER_SERVER_JAR}")
    tmp_dir = Path(tempfile.mkdtemp(prefix="zcraft_vanilla_reports_"))
    subprocess.run(
        [
            "java",
            "-DbundlerMainClass=net.minecraft.data.Main",
            "-jar",
            str(PAPER_SERVER_JAR),
            "--reports",
            "--output",
            str(tmp_dir),
        ],
        cwd=tmp_dir,
        check=True,
    )
    return tmp_dir / "reports"


def parse_synchronized_registries() -> list[dict]:
    if not PAPER_BASE_DATA.exists():
        raise SystemExit(f"Paper base resources not found: {PAPER_BASE_DATA}")
    result: list[dict] = []
    for reg_path in SYNCHRONIZED_REGISTRIES:
        reg_dir = PAPER_BASE_DATA / reg_path
        if not reg_dir.exists():
            continue
        entries = sorted(
            f"minecraft:{p.relative_to(reg_dir).with_suffix('').as_posix()}"
            for p in reg_dir.rglob("*.json")
        )
        if not entries:
            continue
        # Pin `minecraft:overworld` to index 0 in dimension_type and `minecraft:plains`
        # to index 0 in worldgen/biome so ZCraft's static IDs stay deterministic and
        # match the exact order sent in ClientboundRegistryDataPacket.
        if reg_path == "dimension_type" and "minecraft:overworld" in entries:
            entries.remove("minecraft:overworld")
            entries.insert(0, "minecraft:overworld")
        if reg_path == "worldgen/biome" and "minecraft:plains" in entries:
            entries.remove("minecraft:plains")
            entries.insert(0, "minecraft:plains")
        result.append({"registry": f"minecraft:{reg_path}", "entries": entries})
    return result


def parse_synchronized_tags(
    synchronized_registries: list[dict],
) -> list[dict]:
    tags_root = PAPER_BASE_DATA / "tags"
    if not tags_root.exists():
        return []

    reg_entry_ids: dict[str, dict[str, int]] = {
        r["registry"]: {name: idx for idx, name in enumerate(r["entries"])}
        for r in synchronized_registries
    }

    result: list[dict] = []
    for r in synchronized_registries:
        reg_id = r["registry"]  # e.g. "minecraft:damage_type"
        rel = reg_id.removeprefix("minecraft:")
        tag_dir = tags_root / rel
        if not tag_dir.exists():
            continue

        raw_tags: dict[str, list[str]] = {}
        for p in sorted(tag_dir.rglob("*.json")):
            tag_name = f"minecraft:{p.relative_to(tag_dir).with_suffix('').as_posix()}"
            data = json.loads(p.read_text(encoding="utf-8"))
            values = []
            for v in data.get("values", []):
                if isinstance(v, str):
                    values.append(v)
                elif isinstance(v, dict) and "id" in v:
                    values.append(v["id"])
            raw_tags[tag_name] = values

        entry_map = reg_entry_ids[reg_id]
        resolved_cache: dict[str, list[int]] = {}

        def resolve(tag_name: str, stack: set[str]) -> list[int]:
            if tag_name in resolved_cache:
                return resolved_cache[tag_name]
            if tag_name in stack:
                return []
            stack.add(tag_name)
            ids: list[int] = []
            seen: set[int] = set()
            for v in raw_tags.get(tag_name, []):
                if v.startswith("#"):
                    for sub_id in resolve(v[1:], stack):
                        if sub_id not in seen:
                            seen.add(sub_id)
                            ids.append(sub_id)
                else:
                    if v in entry_map:
                        eid = entry_map[v]
                        if eid not in seen:
                            seen.add(eid)
                            ids.append(eid)
            stack.remove(tag_name)
            resolved_cache[tag_name] = ids
            return ids

        tags_list = [
            {"id": tag_name, "entries": resolve(tag_name, set())}
            for tag_name in sorted(raw_tags.keys())
        ]
        if tags_list:
            result.append({"registry": reg_id, "tags": tags_list})
    return result


def ordered_protocol_keys(vanilla_registries: dict, registry_key: str) -> list[str]:
    entries = vanilla_registries[registry_key]["entries"]
    ordered = sorted(entries.items(), key=lambda kv: kv[1]["protocol_id"])
    for idx, (name, meta) in enumerate(ordered):
        if meta["protocol_id"] != idx:
            raise ValueError(
                f"Non-contiguous protocol_id in {registry_key}: {name} has {meta['protocol_id']} != {idx}"
            )
    return [name for name, _ in ordered]


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--reports-dir",
        type=Path,
        default=None,
        help="Path to Mojang DataGenerator `reports/` directory",
    )
    args = parser.parse_args()

    if not PAPER_MC_JAVA.exists():
        raise SystemExit(f"Paper source directory not found: {PAPER_MC_JAVA}")

    OUT_DIR.mkdir(parents=True, exist_ok=True)
    reports_dir = ensure_vanilla_reports(args.reports_dir)

    # 1. Version metadata
    version_data = json.loads((PAPER_MC_RES / "version.json").read_text(encoding="utf-8"))
    (OUT_DIR / "version.json").write_text(
        json.dumps(version_data, indent=2) + "\n", encoding="utf-8"
    )

    # 2. Protocol packet ID tables
    packet_types = parse_packet_types()
    protocols = parse_protocols(packet_types)
    packets_out = {
        "mc_version": version_data["id"],
        "protocol_version": version_data["protocol_version"],
        "states": protocols,
    }
    (OUT_DIR / "packets.json").write_text(
        json.dumps(packets_out, indent=2) + "\n", encoding="utf-8"
    )

    # 3. Core game registries & exact vanilla BlockState ranges
    vanilla_regs = json.loads((reports_dir / "registries.json").read_text(encoding="utf-8"))
    vanilla_blocks = json.loads((reports_dir / "blocks.json").read_text(encoding="utf-8"))

    entity_types = ordered_protocol_keys(vanilla_regs, "minecraft:entity_type")
    blocks = ordered_protocol_keys(vanilla_regs, "minecraft:block")
    items = ordered_protocol_keys(vanilla_regs, "minecraft:item")

    # Compact per-block state range: [first_state_id, state_count, default_state_id]
    block_states: list[list[int]] = []
    total_block_states = 0
    for block_name in blocks:
        states = vanilla_blocks[block_name]["states"]
        first_id = states[0]["id"]
        count = len(states)
        default_id = next(s["id"] for s in states if s.get("default"))
        block_states.append([first_id, count, default_id])
        total_block_states = max(total_block_states, first_id + count)

    synchronized_registries = parse_synchronized_registries()
    synchronized_tags = parse_synchronized_tags(synchronized_registries)
    biomes = next(
        r["entries"]
        for r in synchronized_registries
        if r["registry"] == "minecraft:worldgen/biome"
    )

    registries_out = {
        "mc_version": version_data["id"],
        "world_version": version_data["world_version"],
        "total_block_states": total_block_states,
        "entity_types": entity_types,
        "blocks": blocks,
        "block_states": block_states,
        "items": items,
        "biomes": biomes,
        "synchronized_registries": synchronized_registries,
        "synchronized_tags": synchronized_tags,
    }
    (OUT_DIR / "registries.json").write_text(
        json.dumps(registries_out, indent=2) + "\n", encoding="utf-8"
    )

    # Print summary
    total = sum(
        len(dirs["serverbound"]) + len(dirs["clientbound"]) for dirs in protocols.values()
    )
    synced_entries = sum(len(r["entries"]) for r in synchronized_registries)
    print(
        f"Extracted MC {version_data['id']} (protocol {version_data['protocol_version']}, "
        f"world {version_data['world_version']}):"
    )
    print(f"  packets:                 {total}")
    print(f"  entity_types:            {len(entity_types)} (player={entity_types.index('minecraft:player')})")
    print(f"  blocks:                  {len(blocks)}")
    print(f"  block_states:            {total_block_states}")
    print(f"  items:                   {len(items)}")
    print(f"  biomes:                  {len(biomes)}")
    print(f"  synchronized_registries: {len(synchronized_registries)} ({synced_entries} entries)")


if __name__ == "__main__":
    main()
