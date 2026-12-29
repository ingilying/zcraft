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


CHAINS = {}
MANIFEST = ROOT / "tests/fixtures/ai/goal_manifest.txt"
MANIFEST_HEADER = "# mob\tselector\tpriority\tgoal\tsource\tflags\tstatus\tevidence"
STATUS = re.compile(r"^(pending|absent|approx:\w+|pass:\w+)$")
# Four-space members of the top-level class. Nested goals sit deeper and are
# reported as `?` so they still show up in the manifest.
MEMBER = re.compile(r"^    (?![}@ ]|return\b|if\b|for\b|while\b|switch\b|try\b|else\b)[^=;]*?\b(\w+)\s*\(")
ADD_GOAL = re.compile(
    r"\b(goalSelector|targetSelector)\s*\.addGoal\(\s*(-?\d+)\s*,\s*(?:new\s+([\w.]+)|this\.(\w+)|(\w+))"
)
MINECRAFT = ENTITY.parents[1]
FLAG_ORDER = ("MOVE", "LOOK", "JUMP", "TARGET")
# receiver.setFlags(...), receiver.addFlag(...), receiver.removeFlag(...)
FLAG_CALL = re.compile(r"(?<![\w.])([\w.]+)\s*\.\s*(setFlags|addFlag|removeFlag)\s*\(")
CLASS_DECL = r"(?m)^[ \t]*(?:(?:public|protected|private|static|final|abstract)\s+)*class\s+{}\b[^{{;]*"
NEW_OF = r"new\s+([\w.]+)\s*(?:<[^()]*>)?\s*\("
FLAGS_REPORT = {
    "forms": Counter(),
    "classes": set(),
    "flagless": set(),
    "conditional": set(),
    "runtime": set(),
    "overrides": set(),
}
_JAVA_FILES = {}
_JAVA_TEXT = {}
_CLASS_FLAGS = {}


def java_files():
    """Simple class name -> Paper source paths, for ambiguity checks."""
    if not _JAVA_FILES:
        for path in MINECRAFT.rglob("*.java"):
            _JAVA_FILES.setdefault(path.stem, []).append(path)
    return _JAVA_FILES


def java_text(path):
    if path not in _JAVA_TEXT:
        _JAVA_TEXT[path] = path.read_text()
    return _JAVA_TEXT[path]


def block(text, start):
    """Return (body, body_start, body_end) of the brace block opening at or after `start`."""
    brace = text.index("{", start)
    depth = 0
    index = brace
    while index < len(text):
        if text[index] == "{":
            depth += 1
        elif text[index] == "}":
            depth -= 1
            if depth == 0:
                return text[brace:index + 1], brace, index + 1
        index += 1
    check(False, "Unbalanced braces in Paper source")


def paren_end(text, start):
    """Offset of the ')' that closes the '(' at `start`."""
    depth = 0
    index = start
    while index < len(text):
        if text[index] == "(":
            depth += 1
        elif text[index] == ")":
            depth -= 1
            if depth == 0:
                return index
        index += 1
    check(False, "Unbalanced parentheses in Paper source")


def class_source(name):
    """(path, text, declaration match) of a top-level or `Outer.Nested` Paper class."""
    outer, simple = name.split(".")[0], name.split(".")[-1]
    paths = java_files().get(outer, [])
    check(paths, f"Unknown Paper class {name}")
    check(len(paths) == 1, f"Ambiguous Paper class name {outer}: {paths}")
    text = java_text(paths[0])
    decl = re.search(CLASS_DECL.format(simple), text)
    check(decl, f"Missing Paper class declaration for {name}")
    return paths[0], text, decl


def superclass(decl):
    """Superclass of a class declaration, ignoring `extends` inside generic bounds."""
    head = decl.group(0)
    simple = re.search(r"class\s+(\w+)", head)[1]
    index = head.index(f"class {simple}") + len(f"class {simple}")
    if head[index:index + 1] == "<":
        depth = 0
        while index < len(head):
            if head[index] == "<":
                depth += 1
            elif head[index] == ">":
                depth -= 1
                if depth == 0:
                    index += 1
                    break
            index += 1
    parent = re.search(r"\bextends\s+([\w.]+)", head[index:])
    return parent[1] if parent else None


def flag_list(argument):
    """Flags of an `EnumSet` argument, or None when it is not a literal set."""
    call = re.match(r"\s*EnumSet\s*\.\s*(\w+)\s*\(", argument)
    if not call:
        return None
    inner = argument[call.end():paren_end(argument, call.end() - 1)]
    if call[1] == "noneOf":
        return []
    if call[1] == "allOf":
        return list(FLAG_ORDER)
    if call[1] not in ("of", "copyOf") or re.search(r"\bclass\b", inner):
        return None
    return re.findall(r"(?:Goal\s*\.\s*Flag\s*\.\s*)?\b(MOVE|LOOK|JUMP|TARGET)\b", inner)


def guarded(text, offset):
    """True when `offset` sits inside control flow or a short-circuit/ternary expression."""
    statement = re.split(r"[;{}]", text[max(0, offset - 400):offset])[-1]
    if re.search(r"\?|&&|\|\|", statement):
        return True
    stack = []
    for index, char in enumerate(text[:offset]):
        if char == "{":
            stack.append(index)
        elif char == "}" and stack:
            stack.pop()
    for brace in stack:
        head = re.split(r"[;{}]", text[max(0, brace - 400):brace])[-1]
        if re.search(r"\b(?:if|else|for|while|switch|try|catch|finally|do)\b", head):
            return True
    return False


def goal_class_flags(name):
    """Flags of the nearest class in the `extends` chain, Goal excluded, whose constructor
    calls setFlags. Chains that do not end at Goal are rejected."""
    if name in _CLASS_FLAGS:
        return _CLASS_FLAGS[name]
    chain = []
    current = name
    while current.split(".")[-1] != "Goal":
        path, text, decl = class_source(current)
        body, start, end = block(text, decl.end())
        chain.append((current, path, text, body, start))
        check(len(chain) < 16, f"Goal chain for {name} does not terminate")
        parent = superclass(decl)
        check(parent, f"Goal chain for {name} does not end at Goal (stopped at {current})")
        current = parent
    flags = ()
    for current, path, text, body, start in chain:
        simple = current.split(".")[-1]
        found = []
        for ctor in re.finditer(rf"(?m)^[ \t]*(?:(?:public|protected|private)\s+)?{simple}\s*\(", body):
            cbody, cstart, _ = block(body, ctor.end())
            for call in re.finditer(r"\bsetFlags\s*\(", cbody):
                site = f"{path.relative_to(ROOT)}:{text.count(chr(10), 0, start + cstart + call.start()) + 1}"
                if guarded(cbody, call.start()):
                    FLAGS_REPORT["conditional"].add(f"{current} {site}")
                    continue
                parsed = flag_list(cbody[call.end():paren_end(cbody, call.end() - 1)])
                check(parsed is not None, f"Unparsed setFlags argument at {site}")
                found.append(tuple(f for f in FLAG_ORDER if f in parsed))
        if found:
            check(len(set(found)) == 1, f"Conflicting constructor flags for {current}: {sorted(set(found))}")
            flags = found[0]
            break
    FLAGS_REPORT["classes"].add(name)
    if not flags:
        FLAGS_REPORT["flagless"].add(name)
    _CLASS_FLAGS[name] = flags
    return flags


def goal_class(name, path, text, span, match):
    """Resolve an addGoal argument to the Paper class it instantiates."""
    if match[3]:
        FLAGS_REPORT["forms"]["inline"] += 1
        return match[3]
    ident = match[4] or match[5]
    declared = rf"(?<![\w.])\w+(?:<[^;=()]*>)?\s+{ident}\s*=\s*\(?\s*{NEW_OF}"
    assigned = rf"this\s*\.\s*{ident}\s*=\s*\(?\s*{NEW_OF}"
    candidates = []
    if match[4]:
        call_end = paren_end(text, text.index("(", match.start()))
        in_argument = re.search(rf"this\s*\.\s*{ident}\s*=\s*\(?\s*new\s", text[match.start():call_end])
        FLAGS_REPORT["forms"]["assign-in-addGoal" if in_argument else "field"] += 1
        for source in [text] + [java_text(p) for p in CHAINS[name] if p != path]:
            candidates += re.findall(assigned, source)
            candidates += re.findall(declared, source)
    else:
        candidates += re.findall(declared, text[span[0]:span[1]])
        FLAGS_REPORT["forms"]["local"] += 1
    check(candidates, f"Cannot resolve goal {ident} in {path.name}")
    check(len(set(candidates)) == 1, f"Ambiguous goal class for {ident} in {path.name}: {sorted(set(candidates))}")
    return candidates[0]


def registration_flags(name, path, text, span, match):
    """Canonical flag list of a registration, including post-registration overrides."""
    flags = goal_class_flags(goal_class(name, path, text, span, match))
    ident = match[4] or match[5]
    if not ident or not span:
        return flags
    expected = f"this.{ident}" if match[4] else ident
    for call in FLAG_CALL.finditer(text, span[0], span[1]):
        if call.start() < match.end() or re.sub(r"\s+", "", call[1]) != expected:
            continue
        site = f"{path.relative_to(ROOT)}:{text.count(chr(10), 0, call.start()) + 1}"
        if call[2] != "setFlags":
            FLAGS_REPORT["runtime"].add(f"{call[1]}.{call[2]} {site}")
            continue
        parsed = flag_list(text[call.end():paren_end(text, call.end() - 1)])
        check(parsed is not None, f"Unparsed setFlags argument at {site}")
        flags = tuple(f for f in FLAG_ORDER if f in parsed)
        FLAGS_REPORT["overrides"].add(f"{expected}.setFlags {site}")
    return flags


def flag_text(flags):
    return "|".join(flags) if flags else "-"


def check_flags(value, line):
    parts = value.split("|")
    check(value == "-" or parts == [f for f in FLAG_ORDER if f in parts], f"Bad manifest flags {line}")


def runtime_flag_sites():
    """Flag mutations outside goal constructors: reported, never guessed."""
    paths = {p for chain in CHAINS.values() for p in chain}
    paths |= set((MINECRAFT / "world/entity/ai/goal").rglob("*.java"))
    for path in sorted(paths):
        text = java_text(path)
        if not FLAG_CALL.search(text):
            continue
        spans = []
        for decl in re.finditer(CLASS_DECL.format(r"\w+"), text):
            simple = re.search(r"class\s+(\w+)", decl.group(0))[1]
            body, start, _ = block(text, decl.end())
            for ctor in re.finditer(rf"(?m)^[ \t]*(?:(?:public|protected|private)\s+)?{simple}\s*\(", body):
                _, cstart, cend = block(body, ctor.end())
                spans.append((start + cstart, start + cend))
        for call in FLAG_CALL.finditer(text):
            if any(start <= call.start() <= end for start, end in spans):
                continue
            FLAGS_REPORT["runtime"].add(
                f"{call[1]}.{call[2]} {path.relative_to(ROOT)}:{text.count(chr(10), 0, call.start()) + 1}"
            )


def members(text):
    """Yield (name, start, end) character spans for top-level class members with bodies."""
    offset = 0
    lines = text.splitlines(keepends=True)
    starts = []
    for line in lines:
        match = MEMBER.match(line)
        if match and not line.rstrip().endswith(";"):
            starts.append((match[1], offset))
        offset += len(line)
    for name, start in starts:
        brace = text.find("{", start)
        semicolon = text.find(";", start)
        if brace < 0 or 0 <= semicolon < brace and "(" not in text[start:semicolon]:
            continue
        depth, index = 0, brace
        while index < len(text):
            if text[index] == "{":
                depth += 1
            elif text[index] == "}":
                depth -= 1
                if depth == 0:
                    break
            index += 1
        yield name, start, index


def goal_rows(name):
    """Static addGoal registrations along the Mob ancestry. A subclass method that
    does not call super hides the ancestors' registrations in that method."""
    rows = []
    hidden = set()
    brain = None
    for path in CHAINS[name]:
        text = java_text(path)
        spans = list(members(text))
        if brain is None and re.search(r"\bBrain<\w+>\s+makeBrain\(", text):
            brain = path.stem
        seen = Counter()
        for match in ADD_GOAL.finditer(text):
            span = next(((start, end) for _, start, end in spans if start <= match.start() <= end), None)
            method = next((m for m, start, end in spans if start <= match.start() <= end), "?")
            if method in hidden:
                continue
            selector = "goal" if match[1] == "goalSelector" else "target"
            goal = (match[3] or match[4] or match[5]).split(".")[-1]
            key = (selector, match[2], goal, method)
            seen[key] += 1
            if seen[key] > 1:
                goal += f"#{seen[key]}"
            line = text.count("\n", 0, match.start()) + 1
            flags = flag_text(registration_flags(name, path, text, span, match))
            rows.append([name, selector, match[2], goal, f"{path.stem}.{method}:{line}", flags])
        for method, start, end in spans:
            if f"super.{method}(" not in text[start:end]:
                hidden.add(method)
    if brain:
        rows.append([name, "brain", "-", "-", f"{brain}.makeBrain", "-"])
    if not rows:
        rows.append([name, "none", "-", "-", CHAINS[name][0].stem, "-"])
    return rows


def row_key(cols):
    return tuple(cols[:4]) + (cols[4].split(":", 1)[0],)


def check_goal_manifest(write):
    """Generated columns must match Paper. Status and evidence columns are maintained by hand."""
    current = {}
    custom = []
    if MANIFEST.is_file():
        for line in MANIFEST.read_text().splitlines():
            if not line or line.startswith("#"):
                continue
            cols = line.split("\t")
            check(len(cols) == 8, f"Malformed manifest row {line}")
            check_flags(cols[5], line)
            check(STATUS.match(cols[6]), f"Unknown manifest status {line}")
            if cols[1] == "custom":
                check(cols[5] == "-", f"Custom row must not claim Paper flags {line}")
                custom.append(cols)
            else:
                check(row_key(cols) not in current, f"Duplicate manifest row {line}")
                current[row_key(cols)] = cols
    generated = []
    for name in sorted(CHAINS):
        for cols in goal_rows(f"{name}"):
            old = current.pop(row_key(cols), None)
            generated.append(cols + (old[6:] if old else ["pending", "-"]))
            check(write or old, f"Paper registration missing from manifest: {cols}")
            check(write or old[4] == cols[4], f"Stale source line for {cols}")
    check(write or not current, f"Manifest rows no longer in Paper: {sorted(current)}")
    rows = sorted(generated + custom, key=lambda c: (c[0], c[1] == "custom"))
    text = "\n".join([MANIFEST_HEADER] + ["\t".join(c) for c in rows]) + "\n"
    if write:
        MANIFEST.write_text(text)
    check(MANIFEST.read_text() == text, "Goal manifest is not in canonical order")
    sources = "".join(p.read_text() for d in ("src", "tests") for p in (ROOT / d).rglob("*.rs"))
    tests = set(re.findall(r"\bfn (\w+)\(", sources))
    for cols in rows:
        check_flags(cols[5], "\t".join(cols))
        evidence = cols[7]
        check(evidence == "-" or evidence.startswith("test:") and evidence[5:] in tests,
              f"Unknown evidence {cols}")
        check(not cols[6].startswith("pass:") or evidence != "-", f"Pass without evidence {cols}")
        check(cols[1] != "custom" or cols[6] != "pending", f"Custom row needs a Rust goal {cols}")
    statuses = Counter(c[6].split(":")[0] for c in rows)
    print(f"Goal manifest verified ({len(rows)} rows: {dict(sorted(statuses.items()))})")
    runtime_flag_sites()
    print(f"Goal flags resolved ({dict(sorted(FLAGS_REPORT['forms'].items()))}, "
          f"{len(FLAGS_REPORT['classes'])} classes, {len(FLAGS_REPORT['flagless'])} flag-less)")
    for kind in ("flagless", "conditional", "runtime", "overrides"):
        for site in sorted(FLAGS_REPORT[kind]):
            print(f"  {kind}: {site}")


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
            CHAINS[name] = [files[cls.split(".")[0]][0] for cls in chain]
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
    parser.add_argument("--write-goals", action="store_true",
                        help="Regenerate goal_manifest.txt, keeping status and evidence columns")
    options = parser.parse_args()
    check_matrix(options.mob)
    check_goal_manifest(options.write_goals)
    if not options.source_only:
        check_trace()
