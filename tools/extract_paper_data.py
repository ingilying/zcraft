#!/usr/bin/env python3
"""Extracts static Minecraft 26.3 / Protocol 777 data from the local Paper source tree.

Outputs JSON files under `data/generated/`:
  - version.json: Minecraft version, protocol version, world data version, pack versions
  - packets.json: Exact sequential packet IDs for all 5 protocol states (serverbound & clientbound)
  - registries.json: Entity types (exact registration order), blocks, items, and biomes
"""

from __future__ import annotations

import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAPER_MC_JAVA = ROOT / "Paper/paper-server/src/minecraft/java/net/minecraft"
PAPER_MC_RES = ROOT / "Paper/paper-server/src/minecraft/resources"
PAPER_API_KEYS = (
    ROOT / "Paper/paper-api/src/generated/java/io/papermc/paper/registry/keys"
)
OUT_DIR = ROOT / "data/generated"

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


def main() -> None:
    if not PAPER_MC_JAVA.exists():
        raise SystemExit(f"Paper source directory not found: {PAPER_MC_JAVA}")

    OUT_DIR.mkdir(parents=True, exist_ok=True)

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

    # 3. Core game registries (entity_types, blocks, items, biomes)
    entity_types = parse_entity_types()
    blocks = parse_paper_key_list("BlockTypeKeys.java", ["minecraft:air", "minecraft:stone"])
    items = parse_paper_key_list("ItemTypeKeys.java", ["minecraft:air", "minecraft:stone"])
    biomes = parse_paper_key_list("BiomeKeys.java", ["minecraft:plains"])

    registries_out = {
        "mc_version": version_data["id"],
        "world_version": version_data["world_version"],
        "entity_types": entity_types,
        "blocks": blocks,
        "items": items,
        "biomes": biomes,
    }
    (OUT_DIR / "registries.json").write_text(
        json.dumps(registries_out, indent=2) + "\n", encoding="utf-8"
    )

    # Print summary
    total = sum(
        len(dirs["serverbound"]) + len(dirs["clientbound"]) for dirs in protocols.values()
    )
    print(
        f"Extracted MC {version_data['id']} (protocol {version_data['protocol_version']}, "
        f"world {version_data['world_version']}):"
    )
    print(f"  packets:      {total}")
    print(f"  entity_types: {len(entity_types)} (player={entity_types.index('minecraft:player')})")
    print(f"  blocks:       {len(blocks)}")
    print(f"  items:        {len(items)}")
    print(f"  biomes:       {len(biomes)}")


if __name__ == "__main__":
    main()
