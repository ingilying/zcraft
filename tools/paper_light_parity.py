"""Build a temporary probe against the supplied Paper bundler and check ZCraft packets."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from paper_server_behavior import paper_server


def build_probe(jar, work, main_class="PaperLightProbe", extra_sources=("ChunkPacketCheck.java",), commands=""):
    tools = Path(__file__).resolve().parent
    classes = work / "classes"
    classes.mkdir()
    dependencies = []
    with ZipFile(jar) as bundle:
        for entry in bundle.namelist():
            if entry.startswith(("META-INF/libraries/", "META-INF/versions/")) and entry.endswith(".jar"):
                dependencies.append(bundle.extract(entry, work))
    javac = Path(os.environ["JAVA_HOME"]) / "bin/javac" if "JAVA_HOME" in os.environ else "javac"
    subprocess.run([javac, "-proc:none", "-cp", os.pathsep.join(dependencies), "-d", classes,
                    *(tools / source for source in extra_sources), tools / f"{main_class}.java"], check=True)
    plugins = work / "plugins"
    plugins.mkdir()
    with ZipFile(plugins / "probe.jar", "w") as probe:
        probe.writestr("plugin.yml", f"name: ZCraft{main_class.removeprefix('Paper')}\nmain: {main_class}\nversion: '1'\napi-version: '26.3'\n{commands}")
        probe.writestr("META-INF/MANIFEST.MF", "Manifest-Version: 1.0\npaperweight-mappings-namespace: mojang\n\n")
        for cls in classes.glob("*.class"):
            probe.write(cls, cls.name)


def main(jar, fixture):
    with TemporaryDirectory(prefix="zcraft-paper-light-") as temp:
        work = Path(temp)
        build_probe(jar, work)
        shutil.copyfile(fixture, work / "frames.bin")
        options = ('server-port=0\ngenerate-structures=false\n'
                   'generator-settings={"biome":"minecraft:plains","layers":[{"block":"minecraft:stone","height":16}]}\n')
        with paper_server(jar, work, options) as console:
            line = console.read_until(lambda s: "ZCRAFT_LIGHT_" in s or "Error loading plugin" in s, 150)
            if "ZCRAFT_LIGHT_OK 4" not in line:
                raise RuntimeError("\n".join(console.log[-50:]))
            print(line)


if __name__ == "__main__":
    main(*map(Path, sys.argv[1:]))
