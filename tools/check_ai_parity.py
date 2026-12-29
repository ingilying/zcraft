"""Check the AI matrix and replay the selector probe against a built Paper bundler."""

from argparse import ArgumentParser
from collections import Counter
from pathlib import Path
import os
import re
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[1]
SERVER = ROOT / "Paper/paper-server"
ENTITY = SERVER / "src/minecraft/java/net/minecraft/world/entity"


def check(condition, message):
    if not condition:
        raise SystemExit(message)


def show_hooks(paths):
    """Index candidate call sites. Overridden and conditional hooks still need review."""
    hook = re.compile(
        r"\b(?:addGoal|removeGoal|removeAllGoals|registerGoals|makeBrain|brainProvider|"
        r"customServerAiStep|aiStep|tick|createNavigation|updateActivity)\s*\("
    )
    for path in paths:
        print(path.relative_to(ENTITY))
        for number, line in enumerate(path.read_text().splitlines(), 1):
            if hook.search(line.split("//")[0]):
                print(f"  {number}  {line.strip()}")


def paper_mobs(inspect):
    check((ENTITY / "EntityTypes.java").is_file(), "Run ./gradlew applyPatches in Paper first")
    ids = dict(re.findall(r'(\w+) = create\("(\w+)"\)', (ENTITY / "EntityTypeIds.java").read_text()))
    source = (ENTITY / "EntityTypes.java").read_text()
    registrations = re.findall(
        r"public static final EntityType<([\w.]+)> (\w+) = register\(\s*EntityTypeIds\.(\w+),([^;]+);", source
    )
    check(ids and len(ids) == len(registrations) == source.count("public static final EntityType<"),
          "Unparsed Paper registrations, check EntityTypes and EntityTypeIds")
    files = {}
    for path in ENTITY.rglob("*.java"):
        files.setdefault(path.stem, []).append(path)
    mobs = {}
    for kind, field, key, builder in registrations:
        check(field == key, f"Unexpected registry key for {field}")
        name = ids[key]
        brain = False
        chain = []
        has_goal = False
        while kind not in ("Mob", "LivingEntity", "Entity"):
            outer = kind.split(".")[0]
            simple = kind.split(".")[-1]
            check(kind not in chain and len(files.get(outer, [])) == 1, f"Ambiguous ancestry for {kind}")
            chain.append(kind)
            source = files[outer][0].read_text()
            brain |= bool(re.search(r"\bBrain<\w+>\s+makeBrain\(", source))
            has_goal |= bool(re.search(r"\b(?:goalSelector|targetSelector)\.addGoal\(", source))
            parent = re.search(rf"\bclass {simple}\b(?:<[^\n]+?>)?\s+extends (\w+)", source)
            check(parent, f"Missing superclass for {kind}")
            kind = parent[1]
        if kind == "Mob":
            check(name not in mobs, f"Duplicate mob {name}")
            check(f"{chain[0]}::new" in builder, f"Review changed factory for {name}")
            mobs[name] = (files[chain[0]][0].relative_to(ROOT), brain, has_goal)
            if inspect == name:
                show_hooks([files[cls][0] for cls in chain])
    check(not inspect or inspect in mobs, f"Unknown mob {inspect}")
    no_goal_or_brain = {name for name, (_, brain, has_goal) in mobs.items() if not brain and not has_goal}
    check(
        no_goal_or_brain == {"bat", "ender_dragon", "giant"},
        f"Unexpected species without addGoal or makeBrain: {sorted(no_goal_or_brain)}",
    )
    return {name: (path, brain) for name, (path, brain, _) in mobs.items()}


def check_matrix(inspect):
    mobs = paper_mobs(inspect)
    eggs = set(re.findall(r'egg!\("[^"]+", "minecraft:(\w+)"', (ROOT / "src/entity/spawn_eggs.in").read_text()))
    rust = (ROOT / "src/entity/ai.rs").read_text().split("pub fn from_name", 1)[1].split("_ => None", 1)[0]
    named = set(re.findall(r'"(\w+)" => Some\(Self::', rust))
    check((eggs | named) <= mobs.keys(), "Unexpected Rust mob IDs")
    seen = set()
    batches = Counter()
    batch = None
    for line in (ROOT / "docs/AI_MOB_MATRIX.md").read_text().splitlines():
        if line.startswith("## A"):
            batch = line[3:]
        if not line.startswith("| `"):
            continue
        name, link, entry, scene, status = [part.strip() for part in line.split("|")[1:-1]]
        name = name.strip("`")
        check(batch and scene and status and name not in seen and name in mobs, f"Invalid row {line}")
        seen.add(name)
        batches[batch] += 1
        path, brain = mobs[name]
        expected_link = f"[{path.stem}](../{path.as_posix()})" + ("★" if brain else "")
        check(link == expected_link, f"Stale Paper link or Brain marker for {name}")
        expected = "枚举" if name in named else "通用" if name in eggs else "待补入口"
        if name == "ender_dragon" and expected == "通用":
            expected += "及龙战"
        check(entry == expected, f"Stale Rust entry for {name}")
        if status != "待核":
            evidence = re.search(r"\[[^]]+\]\(([^)]+)\)", status)
            check(evidence, f"Missing evidence for {name}")
            target = evidence[1].split("#", 1)[0]
            check(target.startswith("https://") or (ROOT / "docs" / target).is_file(),
                  f"Broken evidence link for {name}")
    check(seen == mobs.keys(), f"Missing mobs {sorted(mobs.keys() - seen)}")
    check(seen == (eggs | named), f"Missing Rust entries {sorted(seen - eggs - named)}")
    plan = (ROOT / "docs/AI_PARITY_PLAN.md").read_text()
    totals = {k: int(v) for k, v in re.findall(r"^\| (A\d+) [^|]+\| (\d+) \|", plan, re.M)}
    check(totals == batches, f"Plan counts differ from {batches}")
    print(f"{len(mobs)} mobs, {sum(brain for _, brain in mobs.values())} Brain, "
          f"{len(named)} named, {len(eggs - named)} generic, missing {sorted(seen - eggs - named)}")


def check_trace():
    bundles = list((SERVER / "build/libs").glob("paper-bundler-*.jar"))
    check(len(bundles) == 1, "Expected one Paper bundler in paper-server/build/libs")
    jar = bundles[0]
    with TemporaryDirectory() as work, ZipFile(jar) as bundle:
        jars = [bundle.extract(item, work) for item in bundle.namelist()
                if item.startswith(("META-INF/versions/", "META-INF/libraries/")) and item.endswith(".jar")]
        ranges = Path(work) / "follow_ranges.txt"
        subprocess.run(
            ["java", "-cp", os.pathsep.join(jars), ROOT / "tools/AiFollowRanges.java", ranges],
            cwd=work, check=True, timeout=90,
        )
        check(ranges.read_text() == (ROOT / "tests/fixtures/ai/follow_ranges.txt").read_text(),
              "Paper base follow ranges changed")
        print(f"Paper base follow ranges verified ({len(ranges.read_text().splitlines())} types)")
        registry = Path(work) / "mob_registry.txt"
        subprocess.run(
            ["java", "-cp", os.pathsep.join(jars), ROOT / "tools/AiMobRegistry.java", registry],
            cwd=work, check=True, timeout=90,
        )
        check(registry.read_text() == (ROOT / "tests/fixtures/ai/mob_registry.txt").read_text(),
              "Paper mob registry snapshot changed")
        print(f"Paper mob registry verified ({len(registry.read_text().splitlines())} types)")
        for name, args in [
            ("goal_selector", []),
            ("paired_selectors", ["paired"]),
            ("goal_instances", ["instances"]),
        ]:
            output = subprocess.check_output(
                ["java", "-cp", os.pathsep.join(jars), ROOT / "tools/AiGoalTrace.java", *args],
                cwd=work, text=True,
            )
            expected = (ROOT / f"tests/fixtures/ai/{name}.txt").read_text()
            check(output == expected, f"Paper {name} trace changed:\n{output}")
            print(f"Paper {name} trace verified ({len(output.splitlines())} steps)")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--mob", help="List candidate AI hooks in a species and its ancestors")
    parser.add_argument("--source-only", action="store_true", help="Skip the built JAR probe")
    options = parser.parse_args()
    check_matrix(options.mob)
    if not options.source_only:
        check_trace()
