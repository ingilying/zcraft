#!/usr/bin/env python3
"""Generate compact gameplay metadata from the official Java 26.3 server.

This runs only Mojang's data generator and a read-only reflection oracle; it does
not start a game server, modify eula.txt, or access a user account.
Usage: python3 tools/generate-game-data.py path/to/server.jar [output.json]
"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import zipfile

SERVER_SHA1 = "33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c"
ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "assets/protocol/777/game_data.json"


def check_server(path: Path) -> None:
    if hashlib.sha1(path.read_bytes()).hexdigest() != SERVER_SHA1:
        raise SystemExit("Expected the official Minecraft Java 26.3 server bundler")


def nested_artifacts(server: Path, root: Path) -> tuple[Path, list[Path]]:
    jars = []
    version = None
    with zipfile.ZipFile(server) as bundle:
        for category in ("libraries", "versions"):
            for line in bundle.read(f"META-INF/{category}.list").decode().splitlines():
                digest, _, relative = line.split("\t")
                data = bundle.read(f"META-INF/{category}/" + relative)
                if hashlib.sha256(data).hexdigest() != digest:
                    raise SystemExit(f"Nested artifact checksum mismatch: {relative}")
                target = root / category / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(data)
                jars.append(target)
                if category == "versions":
                    if version is not None:
                        raise SystemExit("Expected one bundled server version")
                    version = target
    if version is None:
        raise SystemExit("Bundled server version is missing")
    return version, jars


def block_tags(server_jar: Path) -> dict[str, list[str]]:
    raw = {}
    prefix = "data/minecraft/tags/block/"
    with zipfile.ZipFile(server_jar) as jar:
        for name in jar.namelist():
            if name.startswith(prefix) and name.endswith(".json"):
                tag = "minecraft:" + name[len(prefix):-5]
                values = json.loads(jar.read(name))["values"]
                raw[tag] = [value if isinstance(value, str) else value["id"] for value in values]
    resolved = {}
    visiting = set()
    def visit(tag: str) -> list[str]:
        if tag in resolved:
            return resolved[tag]
        if tag in visiting:
            raise SystemExit(f"Cyclic block tag: {tag}")
        visiting.add(tag)
        values = []
        for value in raw.get(tag, []):
            if value.startswith("#"):
                values.extend(visit(value[1:]))
            else:
                values.append(value)
        visiting.remove(tag)
        resolved[tag] = sorted(set(values))
        return resolved[tag]
    for tag in raw:
        visit(tag)
    return dict(sorted(resolved.items()))


def main() -> None:
    if len(sys.argv) not in (2, 3):
        raise SystemExit(__doc__)
    server = Path(sys.argv[1]).resolve()
    output = Path(sys.argv[2]).resolve() if len(sys.argv) == 3 else OUTPUT
    check_server(server)
    java = os.environ.get("JAVA_BIN", "java")
    with tempfile.TemporaryDirectory(prefix="zcraft-game-data-") as temporary:
        root = Path(temporary)
        version, jars = nested_artifacts(server, root)
        subprocess.run([
            java, "-Dfile.encoding=UTF-8", "-DbundlerMainClass=net.minecraft.data.Main",
            "-jar", str(server), "--reports",
        ], cwd=root, check=True, stdout=subprocess.DEVNULL, timeout=120)
        reports = root / "generated/reports"
        blocks_report = json.loads((reports / "blocks.json").read_text())
        item_components_dir = reports / "minecraft/components/item"
        items_report = {
            f"minecraft:{path.stem}": json.loads(path.read_text())
            for path in sorted(item_components_dir.glob("*.json"))
        }
        registries = json.loads((reports / "registries.json").read_text())
        classpath = os.pathsep.join(str(path) for path in jars)
        oracle = subprocess.run([
            java, "-Dfile.encoding=UTF-8", "-cp", classpath,
            str(ROOT / "tools/GameDataOracle.java"),
        ], cwd=root, check=True, capture_output=True, text=True, timeout=120)
        runtime = {}
        craft_remainders = {}
        for line in oracle.stdout.splitlines():
            fields = line.split("\t")
            if len(fields) == 3 and fields[0] == "REMAINDER":
                craft_remainders[fields[1]] = fields[2]
                continue
            if len(fields) != 13:
                continue
            state, block, hardness, correct, air, liquid, occludes, replaceable, collision, skylight, emission, light_block, item = fields
            runtime[int(state)] = {
                "block": block, "hardness": float(hardness), "correct_tool": correct == "true",
                "air": air == "true", "liquid": liquid == "true", "occludes": occludes == "true",
                "replaceable": replaceable == "true", "collision": collision == "true",
                "skylight": skylight == "true", "light_emission": int(emission),
                "light_block": int(light_block), "item": item,
            }
        state_count = sum(len(block["states"]) for block in blocks_report.values())
        if len(runtime) != state_count:
            raise SystemExit(f"Oracle returned {len(runtime)} of {state_count} block states")

        item_ids = registries["minecraft:item"]["entries"]
        blocks = []
        states = []
        block_index = {}
        for name, report in blocks_report.items():
            index = len(blocks)
            block_index[name] = index
            first = len(states)
            default = None
            item_name = None
            for state in report["states"]:
                state_id = state["id"]
                facts = runtime.pop(state_id)
                if facts.pop("block") != name:
                    raise SystemExit(f"State {state_id} belongs to the wrong block")
                candidate = facts.pop("item")
                item_name = candidate if item_name is None else item_name
                if candidate != item_name:
                    raise SystemExit(f"Block item differs by state: {name}")
                if state.get("default"):
                    default = state_id
                states.append({"id": state_id, "properties": state.get("properties", {}), **facts})
            if default is None:
                raise SystemExit(f"Block has no default state: {name}")
            blocks.append({
                "name": name, "default_state": default, "first_state": first,
                "state_count": len(report["states"]), "properties": report.get("properties", {}),
                "item": None if item_name == "minecraft:air" else item_name,
            })
        if runtime:
            raise SystemExit("Oracle returned unknown block states")

        tags = {}
        for name, members in block_tags(version).items():
            tags[name] = [block_index[member] for member in members if member in block_index]
        burn_times = {}
        with zipfile.ZipFile(version) as jar:
            prefix = "data/minecraft/context_int_provider/"
            for name in jar.namelist():
                if name.startswith(prefix) and name.endswith(".json"):
                    key = "minecraft:" + name[len(prefix):-5]
                    val = json.loads(jar.read(name))
                    if isinstance(val, int):
                        burn_times[key] = val
                    elif isinstance(val, dict) and isinstance(val.get("left"), int):
                        burn_times[key] = val["left"]

        fuels = {}
        items = []
        for name, report in items_report.items():
            components = report["components"]
            tool = components.get("minecraft:tool")
            rules = []
            if tool:
                for rule in tool["rules"]:
                    values = rule["blocks"] if isinstance(rule["blocks"], list) else [rule["blocks"]]
                    rules.append({
                        "blocks": values,
                        **({"speed": rule["speed"]} if "speed" in rule else {}),
                        **({"correct_for_drops": rule["correct_for_drops"]} if "correct_for_drops" in rule else {}),
                    })
            fuel = components.get("minecraft:cooking_fuel")
            if isinstance(fuel, dict):
                bt = fuel.get("burn_time")
                if isinstance(bt, int) and bt > 0:
                    fuels[name] = bt
                elif isinstance(bt, str) and bt in burn_times:
                    fuels[name] = burn_times[bt]
            use_rem = components.get("minecraft:use_remainder")
            if isinstance(use_rem, dict) and isinstance(use_rem.get("id"), str) and name not in craft_remainders:
                craft_remainders[name] = use_rem["id"]
            item_components = {}
            food = components.get("minecraft:food")
            if isinstance(food, dict):
                consumable = components.get("minecraft:consumable") or {}
                consume_seconds = float(consumable.get("consume_seconds", 1.6))
                item_components["food"] = {
                    "nutrition": int(food["nutrition"]),
                    "saturation": float(food["saturation"]),
                    "always_edible": bool(food.get("can_always_eat", False)),
                    "eat_ticks": max(1, round(consume_seconds * 20.0)),
                }

            attr_mods = components.get("minecraft:attribute_modifiers") or []
            equippable = components.get("minecraft:equippable")
            if (
                isinstance(equippable, dict)
                and equippable.get("slot") in ("head", "chest", "legs", "feet")
                and "allowed_entities" not in equippable
            ):
                slot_name = equippable["slot"]
                defense = 0.0
                toughness = 0.0
                kb_res = 0.0
                for mod in attr_mods:
                    if mod.get("operation") == "add_value" and mod.get("slot") in (slot_name, "armor", "any"):
                        atype = mod.get("type")
                        amt = float(mod.get("amount", 0.0))
                        if atype == "minecraft:armor":
                            defense += amt
                        elif atype == "minecraft:armor_toughness":
                            toughness += amt
                        elif atype == "minecraft:knockback_resistance":
                            kb_res += amt
                equip_sound = equippable.get("equip_sound", "minecraft:item.armor.equip_generic")
                if isinstance(equip_sound, dict):
                    equip_sound = equip_sound.get("sound_id", "minecraft:item.armor.equip_generic")
                item_components["equippable"] = {
                    "slot": slot_name,
                    "defense": round(defense, 4),
                    "toughness": round(toughness, 4),
                    "knockback_resistance": round(kb_res, 4),
                    "equip_sound": str(equip_sound),
                    "swappable": bool(equippable.get("swappable", True)),
                    "damage_on_hurt": bool(equippable.get("damage_on_hurt", True)),
                }

            weapon = components.get("minecraft:weapon")
            dmg_delta = 0.0
            speed_delta = 0.0
            has_combat_attr = False
            for mod in attr_mods:
                if mod.get("operation") == "add_value" and mod.get("slot") in ("mainhand", "hand", "any"):
                    atype = mod.get("type")
                    amt = float(mod.get("amount", 0.0))
                    if atype == "minecraft:attack_damage":
                        dmg_delta += amt
                        has_combat_attr = True
                    elif atype == "minecraft:attack_speed":
                        speed_delta += amt
                        has_combat_attr = True
            if isinstance(weapon, dict) or has_combat_attr:
                item_components["weapon"] = {
                    "attack_damage": round(1.0 + dmg_delta, 4),
                    "attack_speed": round(max(0.1, 4.0 + speed_delta), 4),
                    "durability_cost": int(weapon.get("item_damage_per_attack", 1)) if isinstance(weapon, dict) else 0,
                    "disable_blocking_ticks": max(0, round(float(weapon.get("disable_blocking_for_seconds", 0.0)) * 20.0)) if isinstance(weapon, dict) else 0,
                }
            entry = {
                "name": name, "id": item_ids[name]["protocol_id"],
                "max_stack": components["minecraft:max_stack_size"],
                "max_damage": components.get("minecraft:max_damage", 0),
                "tool_rules": rules,
                "block": block_index.get(name),
            }
            if item_components:
                entry["components"] = item_components
            items.append(entry)
        items.sort(key=lambda item: item["id"])
        data = {
            "format": 1, "minecraft": "26.3", "protocol": 777,
            "server_sha1": SERVER_SHA1, "blocks": blocks, "states": states,
            "block_tags": tags, "items": items,
            "fuels": dict(sorted(fuels.items())),
            "craft_remainders": dict(sorted(craft_remainders.items())),
        }
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(json.dumps(data, separators=(",", ":"), sort_keys=True) + "\n")
        print(f"wrote {output}: {len(blocks)} blocks, {len(states)} states, {len(items)} items, {len(tags)} block tags")


if __name__ == "__main__":
    main()
