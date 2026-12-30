"""Collect fixed-tick snapshots from a dedicated Paper server in a temporary world."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
from queue import Empty, Queue
import re
import shutil
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
import time


class Console:
    def __init__(self, process):
        self.process = process
        self.lines = Queue()
        self.log = []
        Thread(target=self.read_output, daemon=True).start()

    def read_output(self):
        for line in self.process.stdout:
            clean = re.sub(r"\x1b\[[0-9;]*m", "", line).rstrip()
            self.log.append(clean)
            self.lines.put(clean)
        self.lines.put(None)

    def read_until(self, predicate, timeout):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                line = self.lines.get(timeout=max(0, deadline - time.monotonic()))
            except Empty:
                break
            if line is None:
                break
            if predicate(line):
                return line
        raise RuntimeError(
            "Paper console timed out or stopped:\n" + "\n".join(self.log[-35:])
        )

    def command(self, *commands):
        before = len(self.log)
        self.process.stdin.write("\n".join((*commands, "say ZCRAFT_COMMAND_END")) + "\n")
        self.process.stdin.flush()
        self.read_until(lambda line: "[Server] ZCRAFT_COMMAND_END" in line, 20)
        return "\n".join(
            line for line in self.log[before:] if "[Server] ZCRAFT_COMMAND_END" not in line
        )

    def game_time(self):
        output = self.command("time query gametime")
        return int(re.search(r"The game time is (\d+) tick", output).group(1))

    def step(self, ticks):
        target = self.game_time() + ticks
        self.command(f"tick step {ticks}")
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            current = self.game_time()
            if current == target:
                return
            if current > target:
                break
            time.sleep(0.05)
        raise RuntimeError(f"Expected game time {target}, got {current}")

    def count(self, position):
        output = self.command(f"data get block {position} Items")
        if "has the following block data:" not in output:
            raise RuntimeError(f"Failed reading container at {position}: {output}")
        counts = re.findall(r'\bcount"?\s*:\s*(\d+)', output)
        if not counts and not output.rstrip().endswith("[]"):
            raise RuntimeError(f"Unrecognized container contents at {position}: {output}")
        return sum(map(int, counts))

    def water_level(self, position):
        # Do not accept delayed output from a previous position or tick.
        marker = f"ZCRAFT_WATER_{len(self.log)}_"
        for _ in range(3):
            output = self.command(
                f"execute if block {position} minecraft:air run say {marker}AIR",
                *(f"execute if block {position} minecraft:water[level={level}] "
                  f"run say {marker}{level}" for level in range(16)),
            )
            match = re.search(rf"\[Server\] {marker}(AIR|\d+)\b", output)
            if match:
                value = match.group(1)
                return None if value == "AIR" else int(value)
        raise RuntimeError(f"Expected water or air at {position}: {output}")


def check_player_chunk_unload(console):
    # Measure the observable loaded state, independent of when the client discards the chunk.
    started = console.game_time()
    console.command("tp VanillaBot 0.5 -48 0.5")
    deadline = time.monotonic() + 45
    while time.monotonic() < deadline:
        output = console.command(
            "time query gametime", "execute unless loaded 4104 80 8 run say REMOTE_UNLOADED"
        )
        if "[Server] REMOTE_UNLOADED" in output:
            elapsed = int(re.search(r"The game time is (\d+) tick", output).group(1)) - started
            if elapsed < 200:
                raise RuntimeError(f"Remote chunk unloaded early after {elapsed} ticks")
            print(f"REMOTE unloaded after {elapsed} ticks")
            return
        time.sleep(0.2)
    raise RuntimeError("Remote chunk stayed loaded after player departure")


def pos(coordinates):
    return " ".join(map(str, coordinates))


def scene(console, case):
    console.read_until(lambda line: "Done (" in line and 'For help, type "help"' in line, 180)
    console.command("tick freeze", "forceload add 0 0")
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        if "[Server] ZCRAFT_CHUNK_READY" in console.command(
            "execute if loaded 1 -47 1 run say ZCRAFT_CHUNK_READY"
        ):
            break
        time.sleep(0.05)
    else:
        raise RuntimeError("Fixture chunk did not load")

    hopper, chest, power, water = (
        pos(case[name]) for name in ("hopper", "chest", "power", "water_corner")
    )
    floor, rim, interior = (" ".join(map(pos, case[name])) for name in (
        "pool_floor", "pool_rim", "pool_interior"
    ))
    console.command(
        f"fill {floor} minecraft:stone",
        f"fill {rim} minecraft:stone",
        f"fill {interior} minecraft:water",
        f"setblock {water} minecraft:air",
        f"setblock {chest} minecraft:chest",
        f"setblock {hopper} minecraft:hopper[facing=down]",
        f"item replace block {hopper} container.0 with minecraft:cobblestone {case['source_count']}",
        f"setblock {power} minecraft:redstone_block",
    )
    if console.count(hopper) != case["source_count"]:
        raise RuntimeError("Failed seeding the hopper:\n" + "\n".join(console.log[-35:]))

    current_tick = 0
    snapshots = []
    for tick in case["snapshots"]:
        if tick > current_tick:
            console.step(tick - current_tick)
        snapshots.append({
            "tick": tick,
            "hopper": console.count(hopper),
            "chest": console.count(chest),
            "water_level": console.water_level(water),
        })
        if tick == case["unlock_after"]:
            console.command(f"setblock {power} minecraft:stone")
        current_tick = tick
    return snapshots


@contextmanager
def paper_server(jar, work, options):
    # A local opt-in applies only to disposable Paper test worlds. Explicit
    # environment settings (including "0") override it.
    accepted = os.environ.get("ZCRAFT_PAPER_EULA_ACCEPTED")
    if accepted is None:
        consent = Path(__file__).resolve().parents[1] / ".zcraft" / "paper-test-eula.txt"
        if consent.is_file() and consent.read_text(encoding="utf-8").strip() == "eula=true":
            accepted = "1"
    if accepted != "1":
        raise SystemExit("Set ZCRAFT_PAPER_EULA_ACCEPTED=1 after accepting the Minecraft EULA.")
    java_home = os.environ.get("JAVA_HOME")
    java = str(Path(java_home) / "bin/java") if java_home else "java"
    (work / "eula.txt").write_text("eula=true\n", encoding="utf-8")
    (work / "server.properties").write_text(
        "server-ip=127.0.0.1\nonline-mode=false\nwhite-list=false\nlevel-type=minecraft:flat\n"
        "level-seed=42\nview-distance=2\nsimulation-distance=2\npause-when-empty-seconds=-1\n"
        + options,
        encoding="utf-8",
    )
    with subprocess.Popen(
        [java, "-Xmx1G", "-jar", str(jar.resolve()), "--nogui"],
        cwd=work, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace",
    ) as process:
        console = Console(process)
        try:
            yield console
        finally:
            if process.poll() is None:
                try:
                    process.stdin.write("stop\n")
                    process.stdin.flush()
                    process.wait(timeout=30)
                except (BrokenPipeError, subprocess.TimeoutExpired):
                    process.kill()
                    process.wait()


def portal_comparison(jar, fixture, java, classpath, data_dir):
    with TemporaryDirectory(prefix="zcraft-paper-portal-") as temp:
        work = Path(temp)
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        options = f"server-port={port}\ngamemode=survival\n"
        # First boot: let Paper create the world metadata (level.dat) for the flat seed-42 world.
        with paper_server(jar, work, options) as console:
            console.read_until(lambda line: 'For help, type "help"' in line and "Done (" in line, 180)
        if not (work / "world/level.dat").is_file():
            raise RuntimeError("Paper did not create world/level.dat")
        # Merge the ZCraft-generated region and player fixture into the Paper-created world.
        # MC 26.3 stores regions per dimension and player data under players/data.
        world = work / "world"
        region_dir = world / "dimensions/minecraft/overworld/region"
        region_dir.mkdir(parents=True, exist_ok=True)
        for region in (fixture / "region").glob("*.mca"):
            shutil.copy2(region, region_dir / region.name)
        player_data = world / "players/data"
        player_data.mkdir(parents=True, exist_ok=True)
        for dat in (fixture / "playerdata").glob("*.dat"):
            shutil.copy2(dat, player_data / dat.name)
        with paper_server(jar, work, options) as console:
            console.read_until(lambda line: 'For help, type "help"' in line and "Done (" in line, 180)
            client = subprocess.run(
                [java, "-cp", classpath, "VanillaHeadlessClient", "127.0.0.1", str(port),
                 "VanillaBot", data_dir, "minecraft:stone", "end_portal_parity"],
                cwd=work, capture_output=True, text=True, encoding="utf-8", errors="replace",
                timeout=150,
            )
            if client.returncode != 0 or "VANILLA_HEADLESS_OK" not in client.stdout:
                raise RuntimeError(
                    f"Paper client failed:\n{client.stdout}\n{client.stderr}\n"
                    f"--- Paper console (tail) ---\n" + "\n".join(console.log[-60:])
                )
        for saved in (world / "players/data").glob("*.dat"):
            shutil.copy2(saved, fixture / "playerdata" / saved.name)
        print(client.stdout, end="")


def probe_position(console, tag):
    raw = console.command(f"data get entity @e[tag={tag},limit=1] Pos")
    match = re.search(r"entity data: \[([^\]]+)\]", raw)
    if not match:
        raise RuntimeError(f"Missing position for {tag}: {raw}")
    x, y, z = (float(value.strip().rstrip("dD")) for value in match[1].split(","))
    return x, y, z


def check_living_contacts(console):
    console.command(
        "setblock 2 110 2 slime_block",
        "setblock 5 110 3 stone",
        "setblock 5 110 2 ladder[facing=north]",
        'summon armor_stand 2.5 111.2 2.5 {Tags:["slime_jump"],Motion:[0d,-0.5d,0d]}',
        'summon armor_stand 5.5 110.8 2.5 {Tags:["ladder"],Motion:[0d,-0.5d,0d]}',
    )
    console.step(1)
    for tag, expected in [("slime_jump", 111.0), ("ladder", 110.65)]:
        _, y, _ = probe_position(console, tag)
        if abs(y - expected) > 1e-6:
            raise RuntimeError(f"Unexpected {tag} height: {y}")
    console.step(1)
    _, y, _ = probe_position(console, "slime_jump")
    if abs(y - 111.43878912) > 1e-6:
        raise RuntimeError(f"Unexpected slime rebound height: {y}")


def check_step_clearance(console):
    # A 1.975-block armor stand needs 2.475 blocks of clearance to climb a slab.
    for tag, z, ceiling in [("step_ok", 2, "stone_slab[type=top]"), ("step_blocked", 5, "stone")]:
        console.command(
            f"fill 2 100 {z} 3 100 {z} stone",
            f"setblock 3 101 {z} stone_slab[type=bottom]",
            f"fill 2 103 {z} 3 103 {z} {ceiling}",
            f'summon armor_stand 2.5 101 {z}.5 '
            f'{{Tags:["{tag}"],Motion:[1d,-0.1d,0d],OnGround:1b}}',
            # Armor stands default to zero step height. Use the player's step height.
            f"attribute @e[tag={tag},limit=1] minecraft:step_height base set 0.6",
        )
    console.step(1)
    for tag, expected_x, expected_y in [("step_ok", 3.5, 101.5), ("step_blocked", 2.75, 101.0)]:
        x, y, _ = probe_position(console, tag)
        if abs(x - expected_x) > 1e-6 or abs(y - expected_y) > 1e-6:
            raise RuntimeError(f"Unexpected {tag} landing: {x}, {y}")


def check_powder_snow(console):
    # Same initial position and motion, varying only equipment and fall distance.
    probes = [("bare", 2, 0, False, 90.8), ("boots", 5, 0, True, 91.0),
              ("impact", 8, 8, True, 90.9)]
    for tag, x, distance, boots, _ in probes:
        console.command(
            f"setblock {x} 90 2 minecraft:powder_snow",
            f'summon armor_stand {x}.5 91.2 2.5 '
            f'{{Tags:["{tag}"],Motion:[0d,-0.4d,0d],fall_distance:{distance}d}}',
        )
        if boots:
            console.command(f"item replace entity @e[tag={tag},limit=1] armor.feet with leather_boots")
    console.step(1)
    for tag, _, _, _, expected in probes:
        _, y, _ = probe_position(console, tag)
        if abs(y - expected) > 1e-6:
            raise RuntimeError(f"Unexpected powder snow height for {tag}, expected {expected}: {y}")


def check_border_slide(console):
    # Move the border to a loaded chunk seam. The item is 0.25 blocks wide.
    console.command(
        "worldborder center 0.0 0.0", "worldborder set 32",
        'summon item 15.5 90.5 5.5 {Tags:["border_slide"],Item:{id:"minecraft:stone",count:1},'
        'Motion:[1d,0d,0.25d],PickupDelay:100s}',
    )
    console.step(1)
    x, _, z = probe_position(console, "border_slide")
    if abs(x - 15.875) > 1e-6 or abs(z - 5.75) > 1e-6:
        raise RuntimeError(f"Unexpected world border slide: {x}, {z}")


def check_fluid_faces(console):
    # A three-source junction, a sealed slab and two equal paths around a wall.
    console.command("fill 1 169 1 12 171 7 stone",
                    "setblock 4 170 4 air", "setblock 5 171 4 air",
                    "setblock 4 171 4 water", "setblock 3 171 4 water",
                    "setblock 4 171 3 water", "setblock 4 171 5 water",
                    "setblock 10 170 4 air",
                    "setblock 10 171 4 oak_slab[type=bottom,waterlogged=true]",
                    "fill 1 180 1 13 180 13 stone", "setblock 9 180 7 air",
                    "setblock 8 181 7 stone", "setblock 7 181 7 water")
    console.step(5)
    for xyz, expected in [("5 171 4", 1), ("4 170 4", 8), ("10 170 4", None),
                          ("7 181 6", 1), ("7 181 8", 1), ("6 181 7", None)]:
        actual = console.water_level(xyz)
        if actual != expected:
            raise RuntimeError(f"Fluid at {xyz}: expected {expected}, got {actual}")


def fluid_scene(console, case):
    console.read_until(lambda line: 'For help, type "help"' in line and "Done (" in line, 180)
    console.command("tick freeze")
    channels = {c["name"]: c for c in case["channels"]}
    cells = {}
    for name, channel in channels.items():
        start, end = channel["from"], channel["to"]
        cells[name] = [pos([x, y, z]) for x in range(start[0], end[0]+1)
                       for y in range(start[1], end[1]+1) for z in range(start[2], end[2]+1)]
    def run(name, command):
        return f'execute in minecraft:{channels[name]["dimension"]} run {command}'
    for dim in sorted({c["dimension"] for c in channels.values()}):
        prefix = f"execute in minecraft:{dim}"
        console.command(f"{prefix} run forceload add 0 0")
        for _ in range(100):
            if "[Server] READY" in console.command(f"{prefix} if loaded 2 162 2 run say READY"):
                break
        else:
            raise RuntimeError(f"Missing fluid fixture chunk in {dim}")
        console.command(f"{prefix} run fill 1 159 1 6 164 11 stone")
    console.command(*(run(n, f'fill {pos(c["from"])} {pos(c["to"])} air') for n, c in channels.items()))
    console.command(*(run(n, f'setblock {cells[n][i]} {c["fluid"]}') for n, c in channels.items()
                      for i in c["sources"]))
    previous = 0
    snapshots = []
    for tick in case["snapshots"]:
        if tick > previous:
            console.step(tick-previous)
        # Paper can flush console messages out of order under load. Only retry
        # missing cells while the clock is frozen, never a differing level.
        pending = {(n, i): xyz for n, row in cells.items() for i, xyz in enumerate(row)}
        values = {}
        for _ in range(3):
            commands = []
            for (name, i), xyz in pending.items():
                for level in range(-1, 9):
                    state = "air" if level < 0 else f'{channels[name]["fluid"]}[level={level}]'
                    marker = f"FLUID_{tick}_{name}_{i}_{level}"
                    commands.append(run(name, f"execute if block {xyz} {state} run say {marker}"))
            output = console.command(*commands)
            pattern = rf"\[Server\] FLUID_{tick}_(\w+)_(\d+)_(-?\d+)"
            for name, index, value in re.findall(pattern, output):
                key = name, int(index)
                if values.setdefault(key, int(value)) != int(value):
                    raise RuntimeError(f"Conflicting readings at tick {tick} for {key}")
                pending.pop(key, None)
            if not pending:
                break
        if pending:
            raise RuntimeError(f"Missing fluid cells at {tick}: {pending}, {output[-500:]}")
        snapshots.append(dict(tick=tick, levels={n: [values[n, i] for i in range(len(row))]
                                                  for n, row in cells.items()}))
        for edit in case["edits"]:
            if tick == edit["after"]:
                n, block = edit["channel"], edit["block"]
                console.command(run(n, f'setblock {cells[n][edit["index"]]} {block}'))
                if block != "air":
                    channels[n]["fluid"] = block
        previous = tick
    check_fluid_faces(console)
    return snapshots


def dynamics_scene(console, case):
    """One frozen world, a single step per row and explicit removal markers."""
    console.read_until(lambda line: "Done (" in line and "For help" in line, 180)
    console.command("tick freeze", "gamerule minecraft:spawn_mobs false",
                    "forceload add -16 0 31 31")
    for x in [-1, 0, 16]:
        for z in [0, 16]:
            for _ in range(100):
                if "[Server] READY" in console.command(f"execute if loaded {x} 80 {z} run say READY"):
                    break
            else:
                raise RuntimeError(f"Unloaded probe chunk at {x}, {z}")
    commands = [f"fill {pos(a)} {pos(b)} {state}" for a, b, state in case["blocks"]]
    for tag, kind, start, velocity, extra in case["probes"]:
        motion = ",".join(f"{v}d" for v in velocity)
        commands.append(f'summon minecraft:{kind} {pos(start)} '
                        f'{{Tags:["{tag}"],Motion:[{motion}],{extra}}}')
    commands.extend(["setblock 1 80 14 redstone_block",
                     "summon tnt 19.5 80 2.5 {fuse:1,explosion_power:2f,NoGravity:1b}"])
    setup = console.command(*commands)
    names = [p[0] for p in case["probes"]]
    frames = []
    for tick in range(case["ticks"] + 1):
        if tick:
            console.step(1)
        output = console.command(*(f"data get entity @e[tag={tag},limit=1]" for tag in names),
                                 "execute if block 4 80 14 moving_piston run time query gametime",
                                 "execute if block 4 80 14 stone run list",
                                 "execute if block 4 80 14 air run seed")
        states = [i for i, label in enumerate(("Seed:", "The game time is", "There are 0 of"))
                  if label in output]
        if len(states) != 1:
            raise RuntimeError(f"Unknown piston state at {tick}: {output[-700:]}")
        frame = {"piston": states[0]}
        for tag in names:
            raw = next((line for line in output.splitlines()
                        if f'"{tag}"' in line and "entity data:" in line), "")
            if not raw:
                if tag != "gust" or tick < 3 or "No entity was found" not in output:
                    raise RuntimeError(f"Missing {tag} tick {tick}: {setup} {output}")
                frame[tag] = None
                continue

            def vector(key):
                match = re.search(r'\b' + key + r'"?:\s*\[([^\]]+)\]', raw)
                if not match:
                    raise RuntimeError(f"Missing {key}: {raw}")
                return [float(v.strip().rstrip("dD")) for v in match[1].split(",")]

            def flag(key):
                match = re.search(r'\b' + key + r'"?:\s*(0b|1b|true|false)', raw)
                if not match:
                    raise RuntimeError(f"Missing {key}: {raw}")
                return match[1] in ("1b", "true")

            health = re.search(r'\bHealth"?:\s*([0-9.]+)', raw)
            frame[tag] = [*vector("Pos"), *vector("Motion"), flag("OnGround"),
                          float(health[1]) if health else None,
                          flag("FallFlying") if tag == "glide" else False]
        frames.append(frame)
    return frames


def physics_scene(console, case):
    console.read_until(lambda line: "Done (" in line and 'For help, type "help"' in line, 180)
    console.command("tick freeze", "forceload add -16 0 16 16", "forceload add 1024 0")
    for x, z in [(-1, 2), (2, 2), (16, 2), (2, 16), (1026, 2)]:
        for _ in range(100):
            if "[Server] READY" in console.command(f"execute if loaded {x} 80 {z} run say READY"):
                break
        else:
            raise RuntimeError(f"Missing physics chunk at {x}, {z}")
    commands = []
    for stand in case.get("stands", []):
        x, y, z = map(int, stand["start"])
        motion = ",".join(f"{v}d" for v in stand["velocity"])
        commands.append(f'fill {x-1} {y-1} {z} 14 {y-1} {z} {stand["floor"]}')
        if pool := stand.get("pool"):
            commands.append(f"fill {x-1} {y} {z-1} 14 {y} {z+1} stone")
            commands.append(f"fill {x} {y} {z} 13 {y} {z} {pool}")
        effects = ""
        if effect := stand.get("effect"):
            effects = f',active_effects:[{{id:"minecraft:{effect}",amplifier:0b,duration:200}}]'
        commands.append(f'summon armor_stand {pos(stand["start"])} '
                        f'{{Tags:["{stand["name"]}"],Motion:[{motion}],Invulnerable:1b,OnGround:1b{effects}}}')
    for xyz, block, props in case.get("blocks", []):
        state = ",".join(f"{k}={v}" for k, v in props.items())
        commands.append(f"setblock {pos(xyz)} minecraft:{block}" + (f"[{state}]" if state else ""))
    for item in case.get("items", []):
        tag = item["name"]
        commands.append(f'summon minecraft:item {pos(item["start"])} '
                        f'{{Tags:["{tag}"],Item:{{id:"minecraft:stone",count:1}},Motion:[0d,0d,0d],PickupDelay:100s}}')
        if "tp" in item:
            commands.append(f'tp @e[tag={tag},limit=1] {pos(item["tp"])}')
        if "velocity" in item:
            # Apply velocity after any teleport, which can reset motion.
            motion = ",".join(f"{v}d" for v in item["velocity"])
            commands.append(f'data merge entity @e[tag={tag},limit=1] {{Motion:[{motion}]}}')
    console.command(*commands)
    samples = []
    for tick in range(1, case["ticks"] + 1):
        console.step(1)
        probes = case.get("stands", case.get("items"))
        output = console.command(*(f'data get entity @e[tag={p["name"]},limit=1]' for p in probes))
        for item in probes:
            tag = item["name"]
            raw = next((line for line in output.splitlines()
                        if f'"{tag}"' in line and "entity data:" in line), "")

            def vector(key):
                match = re.search(r'\b' + key + r'"?:\s*\[([^\]]+)\]', raw)
                if not match:
                    raise RuntimeError(f"Missing {key} at tick {tick}: {raw}")
                return [float(v.strip().rstrip("dD")) for v in match[1].split(",")]
            ground = re.search(r'\bOnGround"?:\s*(0b|1b|true|false)', raw)
            if not ground:
                raise RuntimeError(f"Missing ground flag: {raw}")
            samples.append(dict(tick=tick, name=tag, position=vector("Pos"),
                                velocity=vector("Motion"), grounded=ground[1] in ("1b", "true")))
    if "stands" in case:
        return samples
    check_powder_snow(console)
    check_step_clearance(console)
    check_living_contacts(console)
    check_border_slide(console)
    return samples


def main():
    if sys.argv[1] == "--movement":
        jar, java, classpath, data_dir = sys.argv[2:]
        with TemporaryDirectory(prefix="zcraft-paper-motion-") as temp:
            with socket.socket() as listener:
                listener.bind(("127.0.0.1", 0))
                port = listener.getsockname()[1]
            work = Path(temp)
            with paper_server(Path(jar), work, f"server-port={port}\ngamemode=survival\n") as console:
                console.read_until(lambda line: 'For help, type "help"' in line and "Done (" in line, 180)
                console.command("gamerule minecraft:respawn_radius 0", "setworldspawn 0 -48 0",
                                "forceload add 0 0")
                for _ in range(100):
                    if "[Server] READY" in console.command("execute if loaded 0 -48 0 run say READY"):
                        break
                else:
                    raise RuntimeError("Missing movement fixture chunk")
                console.command("fill 0 -49 0 15 -49 5 stone",
                                "setblock 10 -48 1 stone_slab[type=bottom]",
                                "setblock 10 -48 3 stone", "setblock 14 -47 2 stone",
                                "fill 27 -42 4 27 -41 4 stone",
                                "fill 9 -47 5 15 -46 7 stone", "fill 10 -46 6 14 -46 6 air",
                                "setblock 10 -46 6 water")
                with subprocess.Popen(
                    [java, "-cp", classpath, "VanillaHeadlessClient", "127.0.0.1", str(port),
                     "VanillaBot", data_dir, "minecraft:stone", "paper_movement"],
                    cwd=work, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace",
                ) as client:
                    probe = Console(client)
                    try:
                        for stage, commands in [
                            ("ELYTRA", ["item replace entity VanillaBot armor.chest with minecraft:elytra"]),
                            ("BOAT", ["summon minecraft:oak_boat 27.5 -42 2.5 {NoGravity:1b}",
                                      "ride VanillaBot mount @e[type=minecraft:oak_boat,limit=1]"]),
                            ("CREATIVE", ["ride VanillaBot dismount", "gamemode creative VanillaBot",
                                          "fill 5 -42 0 5 -40 0 minecraft:stone",
                                          "tp VanillaBot 0.5 -42 0.5"]),
                            ("SPECTATOR", ["gamemode spectator VanillaBot", "tp VanillaBot 0.5 -42 0.5"]),
                            ("UNCHECKED", ["gamerule minecraft:player_movement_check false"]),
                            ("CHECKED", ["gamerule minecraft:player_movement_check true"]),
                            ("REMOTE", ["gamemode creative VanillaBot", "tp VanillaBot 4104 80 8"]),
                        ]:
                            probe.read_until(lambda line: f"FIXTURE {stage}" in line, 60)
                            if stage == "REMOTE":
                                ready = console.command("execute unless loaded 4104 80 8 run say REMOTE_COLD")
                                if "[Server] REMOTE_COLD" not in ready:
                                    raise RuntimeError("Expected unloaded teleport target: " + ready)
                            console.command(*commands)
                            client.stdin.write("1")
                            client.stdin.flush()
                        probe.read_until(lambda line: "FIXTURE DEPART" in line, 60)
                        check_player_chunk_unload(console)
                        client.stdin.write("1")
                        client.stdin.flush()
                        probe.read_until(lambda line: "VANILLA_HEADLESS_OK" in line, 30)
                        if client.wait(timeout=10) != 0:
                            raise RuntimeError("Movement replay failed")
                        print("\n".join(probe.log))
                    finally:
                        if client.poll() is None:
                            client.kill()
        return
    if sys.argv[1] == "--end-portal":
        jar, fixture, java, classpath, data_dir = sys.argv[2:]
        portal_comparison(Path(jar), Path(fixture), java, classpath, data_dir)
        return
    jar, fixture = map(Path, sys.argv[1:])
    case = json.loads(fixture.read_text(encoding="utf-8"))
    with TemporaryDirectory(prefix="zcraft-paper-server-") as temp:
        moving_entities = "items" in case or "stands" in case or "probes" in case
        if moving_entities:
            # Keep dropped items and armor stands ticking without a connected player.
            (Path(temp) / "spigot.yml").write_text(
                "world-settings:\n  default:\n    entity-activation-range:\n      misc: 0\n"
                + ("      animals: 0\n      monsters: 0\n" if "probes" in case else ""),
                encoding="utf-8")
        with paper_server(jar, Path(temp), "server-port=0\n") as console:
            driver = fluid_scene if "channels" in case else physics_scene if moving_entities else scene
            if "probes" in case:
                driver = dynamics_scene
            snapshots = driver(console, case)
        print(json.dumps(snapshots))


if __name__ == "__main__":
    main()
