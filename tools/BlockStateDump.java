// Dumps the block state property table of the local Paper (Mojang-mapped) server jar into
// `assets/generated/block_states.json`, indexed by vanilla global `BlockState` ID (`Block.getId`).
//
// Only states that differ from their block's default state are stored; default states are
// resolved from `assets/generated/registries.json`.
//
// Usage (from the repo root, after `./gradlew :paper-server:...` produced the remapped jar):
//   CP="Paper/paper-server/build/tmp/macheRemapJar/unsigned-server.jar:$(find ~/.gradle/caches/modules-2 -name '*.jar' | tr '\n' ':')"
//   javac -nowarn -cp "$CP" -d /tmp/blockstates tools/BlockStateDump.java
//   java -cp "/tmp/blockstates:$CP" BlockStateDump assets/generated/block_states.json
//
// Output shape:
//   { "total_block_states": N,
//     "blocks": [ { "name": "minecraft:oak_log", "default": 123,
//                   "states": [ [124, "axis=x"], [125, "axis=z"] ] }, ... ] }
// where each state entry is `[state_id, "key=value,key=value"]` with properties sorted by key.

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;

import net.minecraft.SharedConstants;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.state.BlockState;
public class BlockStateDump {
    private static String encode(Map<String, String> properties) {
        StringBuilder props = new StringBuilder();
        for (Map.Entry<String, String> entry : properties.entrySet()) {
            if (props.length() > 0) {
                props.append(',');
            }
            props.append(entry.getKey()).append('=').append(entry.getValue());
        }
        return props.toString();
    }

    public static void main(String[] args) throws IOException {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();

        StringBuilder sb = new StringBuilder();
        sb.append("{\n  \"total_block_states\": ")
            .append(Block.BLOCK_STATE_REGISTRY.size())
            .append(",\n  \"blocks\": [\n");

        int blocks = 0;
        int states = 0;
        boolean firstBlock = true;
        for (Block block : BuiltInRegistries.BLOCK) {
            String name = BuiltInRegistries.BLOCK.getKey(block).toString();
            int defaultId = Block.getId(block.defaultBlockState());

            Map<String, String> defaultValues = new TreeMap<>();
            block.defaultBlockState().getValues()
                .forEach(v -> defaultValues.put(v.property().getName(), v.valueName()));

            List<String> entries = new ArrayList<>();
            for (BlockState state : block.getStateDefinition().getPossibleStates()) {
                int id = Block.getId(state);
                if (id == defaultId) {
                    continue;
                }
                Map<String, String> sorted = new TreeMap<>();
                state.getValues().forEach(v -> sorted.put(v.property().getName(), v.valueName()));
                if (sorted.equals(defaultValues)) {
                    continue;
                }
                entries.add("[" + id + ",\"" + encode(sorted) + "\"]");
                states++;
            }

            if (!firstBlock) {
                sb.append(",\n");
            }
            firstBlock = false;
            sb.append("    {\"name\": \"").append(name).append("\", \"default\": ").append(defaultId)
                .append(", \"default_properties\": \"").append(encode(defaultValues)).append('"');
            if (!entries.isEmpty()) {
                sb.append(", \"states\": [").append(String.join(",", entries)).append(']');
            }
            sb.append('}');
            blocks++;
        }

        sb.append("\n  ]\n}\n");
        Path out = Path.of(args.length > 0 ? args[0] : "assets/generated/block_states.json");
        Files.createDirectories(out.getParent());
        Files.writeString(out, sb.toString(), StandardCharsets.UTF_8);
        System.err.println("wrote " + out + " blocks=" + blocks + " non_default_states=" + states);
    }
}
