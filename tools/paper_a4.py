"""Sample A4 and A5 lifecycle transitions from a frozen, disposable Paper world."""
from itertools import product
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import re
import sys

from paper_server_behavior import paper_server, probe_position


def scene(console, families=False, endermites=False):
    console.read_until(lambda line: "Done (" in line and "For help" in line, 180)
    console.command("tick freeze", "time set midnight", "difficulty normal",
                    "gamerule minecraft:spawn_mobs false", "gamerule minecraft:mob_griefing false",
                    "forceload add 0 -16 47 31")
    for x, z in product((0, 16, 32), (-16, 0, 16)):
        for _ in range(100):
            if "[Server] READY" in console.command(f"execute if loaded {x} 80 {z} run say READY"):
                break
        else:
            raise RuntimeError("Unloaded A4 probe chunk")
    animals = ["cow", "mooshroom", "sheep", "pig", "chicken"]
    console.command("fill 0 79 -16 47 79 31 dirt")
    if endermites:
        return endermite_scene(console)
    if families:
        return family_scene(console, animals)
    console.command(
        "fill 12 80 5 14 83 7 water",
        'summon creeper 3.5 80 4.5 {NoAI:1b,ignited:1b,Fuse:3s,PersistenceRequired:1b}',
        'summon zombie 13.5 80 6.5 {DrownedConversionTime:1,PersistenceRequired:1b}',
        'summon skeleton 22.5 80 6.5 {PersistenceRequired:1b,Tags:["skeleton_probe"]}',
        'summon wolf 20.5 80 6.5 {NoAI:1b}',
        *(f'summon {name} {10 + i*4}.5 80 13.5 {{Age:-2,PersistenceRequired:1b}}'
          for i, name in enumerate(animals)))
    frames = []
    previous = 0
    escaped = False
    for tick in [0, 1, 2, 3, 4, 20, 40, 60]:
        if tick:
            console.step(tick - previous)
        previous = tick
        checks = {"creeper": 'entity @e[type=creeper]',
                  "floor": "block 3 79 4 dirt",
                  "zombie": "entity @e[type=zombie]",
                  "drowned": "entity @e[type=drowned]"}
        # Console chat broadcasts may arrive out of order. Snapshot the
        # conditions synchronously and read one compound with explicit zeros.
        out = console.command(
            "data modify storage zcraft:a4 flags set value {}",
            *(f"execute store success storage zcraft:a4 flags.{name} int 1 if {cond}"
              for name, cond in checks.items()),
            "data get storage zcraft:a4 flags",
            *(f"data get entity @e[type={kind},limit=1] Age" for kind in animals),
        )
        flags = {name: value == "1" for name, value in
                 re.findall(r"\b(\w+): ([01])(?=[,}])", out)}
        if flags.keys() != checks.keys():
            raise RuntimeError(out)
        ages = list(map(int, re.findall(r"entity data: (-?\d+)", out)))
        if len(ages) != len(animals):
            raise RuntimeError(out)
        x, _, z = probe_position(console, "skeleton_probe")
        escaped |= (x - 20.5)**2 + (z - 6.5)**2 > 9
        frames.append({
            "tick": tick,
            **flags,
            "ages": ages,
            "escaped": escaped if tick == 60 else None,
        })
    return frames


def endermite_scene(console):
    # NoAI suppresses goals but does not pause Endermite.aiStep.
    console.command(
        'summon endermite 4.5 80 4.5 {NoAI:1b,Lifetime:2398,Tags:["aging"]}',
        'summon endermite 8.5 80 4.5 {NoAI:1b,Lifetime:2398,PersistenceRequired:1b,Tags:["paused"]}',
        'summon endermite 12.5 80 4.5 {NoAI:1b,Lifetime:2400,PersistenceRequired:1b,Tags:["expired"]}',
        'summon giant 28.5 80 4.5 {PersistenceRequired:1b,Tags:["giant_probe"]}',
        'summon cow 34.5 80 4.5 {NoAI:1b,Tags:["attacker"]}',
        "damage @e[tag=giant_probe,limit=1] 4 minecraft:generic by @e[tag=attacker,limit=1]")
    frames = []
    previous = 0
    for tick in (0, 1, 2, 3, 30):
        if tick:
            console.step(tick - previous)
        previous = tick
        out = console.command(
            "data modify storage zcraft:a5 life set value {aging:-1,paused:-1,expired:-1}",
            *(f"execute if entity @e[tag={name}] store result storage zcraft:a5 life.{name} int 1 run data get entity "
              f"@e[tag={name},limit=1] Lifetime" for name in ("aging", "paused", "expired")),
            "execute store result storage zcraft:a5 life.health int 1 run data get entity @e[tag=giant_probe,limit=1] Health",
            "data get storage zcraft:a5 life")
        life = {name: int(value) for name, value in re.findall(r"\b(aging|paused|expired|health): (-?\d+)", out)}
        if len(life) != 4:
            raise RuntimeError(out)
        x, _, z = probe_position(console, "giant_probe")
        frames.append({"tick": tick, **life, "giant_stationary": abs(x - 28.5) + abs(z - 4.5) < 1e-6})
    return frames


def family_scene(console, animals):
    # Separate lanes keep all breeding pairs outside the parent search box.
    for i, kind in enumerate(animals):
        z = i * 8 - 8
        console.command(
            f'summon {kind} 10.5 80 {z + 0.5} {{NoAI:1b}}',
            f'summon {kind} 4.5 80 {z + 0.5} {{Age:-24000,Tags:["young_{kind}"]}}',
            *(f'summon {kind} {x}.5 80 {z + 0.5} {{InLove:600}}' for x in (25, 27)))
    frames = []
    previous = 0
    for tick in [0, 20, 40, 57, 60, 80]:
        if tick:
            console.step(tick - previous)
        previous = tick
        out = console.command(
            "data modify storage zcraft:a4 family set value {}",
            *(f"execute store result storage zcraft:a4 family.{kind} int 1 if entity @e[type={kind}]"
              for kind in animals),
            "data get storage zcraft:a4 family")
        counts = {kind: int(value) for kind, value in re.findall(r"\b(\w+): (\d+)(?=[,}])", out)}
        if counts.keys() != set(animals):
            raise RuntimeError(out)
        near = []
        if tick in (0, 40):
            for i, kind in enumerate(animals):
                x, _, z = probe_position(console, f"young_{kind}")
                near.append((x - 10.5)**2 + (z - (i * 8 - 7.5))**2 <= 16)
        frames.append({"tick": tick, "near": near, "counts": [counts[k] for k in animals]})
    return frames


if __name__ == "__main__":
    with TemporaryDirectory(prefix="zcraft-a4-") as temp:
        work = Path(temp)
        (work / "spigot.yml").write_text(
            "world-settings:\n  default:\n    entity-activation-range:\n      animals: 0\n      monsters: 0\n")
        with paper_server(Path(sys.argv[1]), work, "server-port=0\n") as server:
            print(json.dumps(scene(server, "--families" in sys.argv[2:], "--endermites" in sys.argv[2:]), indent=2))
