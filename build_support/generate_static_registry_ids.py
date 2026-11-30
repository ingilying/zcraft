#!/usr/bin/env python3
"""Refresh protocol-777 tag registry IDs from Mojang's SHA-1-pinned server report.

Requires Java 25+. This runs only Minecraft's data report generator (not a server).
Normal Cargo builds use the checked-in snapshot and do not require Java.
Usage: python3 build_support/generate_static_registry_ids.py /path/to/server.jar
"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

SERVER_SHA1 = "33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c"
REGISTRIES = (
    "block", "entity_type", "fluid", "game_event",
    "item", "point_of_interest_type", "potion",
)


def snapshot(report):
    result = {}
    for name in REGISTRIES:
        entries = report[f"minecraft:{name}"]["entries"]
        ids = {key: value["protocol_id"] for key, value in sorted(entries.items())}
        if sorted(ids.values()) != list(range(len(ids))):
            raise ValueError(f"noncontiguous or duplicate IDs for {name}")
        result[f"minecraft:{name}"] = ids
    return {
        "minecraft_version": "26.3",
        "source_jar_sha1": SERVER_SHA1,
        "registries": result,
    }


def main():
    jar = Path(sys.argv[1]).resolve()
    if hashlib.sha1(jar.read_bytes()).hexdigest() != SERVER_SHA1:
        raise ValueError("expected official Minecraft 26.3 server.jar")
    java = os.environ.get("JAVA_BIN", "java")
    with tempfile.TemporaryDirectory(prefix="zcraft-registry-report-") as directory:
        subprocess.run([
            java, "-DbundlerMainClass=net.minecraft.data.Main", "-jar", str(jar),
            "--reports", "--output", "generated",
        ], cwd=directory, check=True)
        report = json.loads((Path(directory) / "generated/reports/registries.json").read_text())
    output = Path(__file__).resolve().parents[1] / "assets/protocol/777/static_registry_ids.json"
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(snapshot(report), indent=2, sort_keys=True) + "\n")
    print(f"Wrote {output}")


if __name__ == "__main__":
    main()
