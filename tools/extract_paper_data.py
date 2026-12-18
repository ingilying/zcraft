#!/usr/bin/env python3
"""Extracts static Minecraft 26.3 / Protocol 777 data from the local Paper source tree.

Outputs JSON files under `data/generated/`:
  - version.json: Minecraft version, protocol version, world data version, pack versions
  - packets.json: Exact sequential packet IDs for all 5 protocol states (serverbound & clientbound)
"""

from __future__ import annotations

import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PAPER_MC_JAVA = ROOT / "Paper/paper-server/src/minecraft/java/net/minecraft"
PAPER_MC_RES = ROOT / "Paper/paper-server/src/minecraft/resources"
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
OP_RE = re.compile(
    r'\.(addPacket|withBundlePacket)\s*\(\s*(\w+)\.(\w+)'
)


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


def parse_protocols(packet_types: dict[tuple[str, str], str]) -> dict[str, dict[str, list[dict]]]:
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

    # Print summary
    total = 0
    print(
        f"Extracted MC {version_data['id']} (protocol {version_data['protocol_version']}, "
        f"world {version_data['world_version']}):"
    )
    for state, dirs in protocols.items():
        sb = len(dirs["serverbound"])
        cb = len(dirs["clientbound"])
        total += sb + cb
        print(f"  {state:<14} serverbound={sb:<3} clientbound={cb:<3}")
    print(f"  TOTAL packets: {total}")


if __name__ == "__main__":
    main()
