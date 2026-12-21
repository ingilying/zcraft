// Dumps the 6D climate parameter tables for Overworld and Nether from Paper 26.3
// (`MultiNoiseBiomeSourceParameterList.Preset.OVERWORLD` and `NETHER`) into
// `assets/generated/biome_parameters.json`, along with reference query vectors.
//
// Usage (from repo root):
//   CP="Paper/paper-server/build/tmp/macheRemapJar/unsigned-server.jar:$(find ~/.gradle/caches/modules-2 -name '*.jar' | tr '\n' ':')"
//   javac -nowarn -cp "$CP" -d /tmp/biomeparams tools/BiomeParametersDump.java
//   java -cp "/tmp/biomeparams:$CP" BiomeParametersDump assets/generated/biome_parameters.json

import com.mojang.datafixers.util.Pair;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.Map;
import net.minecraft.resources.ResourceKey;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.biome.Climate;
import net.minecraft.world.level.biome.MultiNoiseBiomeSourceParameterList;

public class BiomeParametersDump {
    public static void main(String[] args) throws IOException {
        Path out = Path.of(args.length > 0 ? args[0] : "assets/generated/biome_parameters.json");

        Map<MultiNoiseBiomeSourceParameterList.Preset, Climate.ParameterList<ResourceKey<Biome>>> presets =
            MultiNoiseBiomeSourceParameterList.knownPresets();
        Climate.ParameterList<ResourceKey<Biome>> overworld =
            presets.get(MultiNoiseBiomeSourceParameterList.Preset.OVERWORLD);
        Climate.ParameterList<ResourceKey<Biome>> nether =
            presets.get(MultiNoiseBiomeSourceParameterList.Preset.NETHER);

        StringBuilder sb = new StringBuilder(1024 * 1024);
        sb.append("{\n");
        appendList(sb, "overworld", overworld.values());
        sb.append(",\n");
        appendList(sb, "nether", nether.values());
        sb.append(",\n");
        appendSamples(sb, overworld, nether);
        sb.append("\n}\n");

        if (out.getParent() != null) {
            Files.createDirectories(out.getParent());
        }
        Files.writeString(out, sb.toString(), StandardCharsets.UTF_8);
        System.out.printf(
            "Wrote %s (overworld=%d, nether=%d)%n",
            out,
            overworld.values().size(),
            nether.values().size()
        );
    }

    private static void appendList(
        StringBuilder sb,
        String key,
        List<Pair<Climate.ParameterPoint, ResourceKey<Biome>>> entries
    ) {
        sb.append("  \"").append(key).append("\": [\n");
        for (int i = 0; i < entries.size(); i++) {
            Pair<Climate.ParameterPoint, ResourceKey<Biome>> pair = entries.get(i);
            Climate.ParameterPoint p = pair.getFirst();
            if (i > 0) sb.append(",\n");
            sb.append("    [")
                .append(p.temperature().min()).append(',').append(p.temperature().max()).append(',')
                .append(p.humidity().min()).append(',').append(p.humidity().max()).append(',')
                .append(p.continentalness().min()).append(',').append(p.continentalness().max()).append(',')
                .append(p.erosion().min()).append(',').append(p.erosion().max()).append(',')
                .append(p.depth().min()).append(',').append(p.depth().max()).append(',')
                .append(p.weirdness().min()).append(',').append(p.weirdness().max()).append(',')
                .append(p.offset()).append(",\"")
                .append(pair.getSecond().identifier())
                .append("\"]");
        }
        sb.append("\n  ]");
    }

    private static void appendSamples(
        StringBuilder sb,
        Climate.ParameterList<ResourceKey<Biome>> overworld,
        Climate.ParameterList<ResourceKey<Biome>> nether
    ) {
        float[][] overworldQueries = new float[][] {
            {0.0F, 0.0F, 0.1F, 0.0F, 0.0F, 0.0F},       // temperate plains/forest
            {-0.8F, 0.0F, 0.2F, 0.0F, 0.0F, 0.0F},      // snowy
            {0.8F, -0.5F, 0.2F, 0.0F, 0.0F, 0.0F},      // desert/badlands
            {0.8F, 0.6F, 0.2F, 0.0F, 0.0F, 0.0F},       // jungle
            {0.0F, 0.0F, -0.6F, 0.0F, 0.0F, 0.0F},      // deep ocean
            {0.0F, 0.0F, -0.3F, 0.0F, 0.0F, 0.0F},      // ocean
            {0.0F, 0.0F, -1.1F, 0.0F, 0.0F, 0.0F},      // mushroom fields
            {0.0F, 0.0F, 0.5F, -0.9F, 0.0F, 0.8F},      // jagged/stony peaks
            {-0.7F, 0.0F, 0.5F, -0.9F, 0.0F, 0.8F},     // frozen/jagged peaks
            {0.0F, 0.85F, 0.2F, 0.0F, 0.5F, 0.0F},      // lush caves
            {0.0F, 0.0F, 0.85F, 0.0F, 0.5F, 0.0F},      // dripstone caves
            {0.0F, 0.0F, 0.2F, -0.6F, 1.1F, 0.0F},      // deep dark
            {0.1F, 0.2F, -0.15F, 0.6F, 0.0F, 0.0F},     // beach/swamp
            {0.3F, 0.0F, 0.1F, 0.6F, 0.0F, 0.0F},       // swamp/mangrove
            {-0.3F, 0.2F, 0.2F, 0.2F, 0.0F, 0.1F},      // taiga
        };
        float[][] netherQueries = new float[][] {
            {0.0F, 0.0F, 0.0F, 0.0F, 0.0F, 0.0F},       // nether_wastes
            {0.0F, -0.5F, 0.0F, 0.0F, 0.0F, 0.0F},      // soul_sand_valley
            {0.4F, 0.0F, 0.0F, 0.0F, 0.0F, 0.0F},       // crimson_forest
            {0.0F, 0.5F, 0.0F, 0.0F, 0.0F, 0.0F},       // warped_forest
            {-0.5F, 0.0F, 0.0F, 0.0F, 0.0F, 0.0F},      // basalt_deltas
        };

        sb.append("  \"reference_samples\": [\n");
        boolean first = true;
        for (float[] q : overworldQueries) {
            if (!first) sb.append(",\n");
            first = false;
            Climate.TargetPoint tp = Climate.target(q[0], q[1], q[2], q[3], q[4], q[5]);
            String biome = overworld.findValue(tp).identifier().toString();
            sb.append("    {\"dim\":\"overworld\",\"point\":[")
                .append(tp.temperature()).append(',')
                .append(tp.humidity()).append(',')
                .append(tp.continentalness()).append(',')
                .append(tp.erosion()).append(',')
                .append(tp.depth()).append(',')
                .append(tp.weirdness())
                .append("],\"biome\":\"").append(biome).append("\"}");
        }
        for (float[] q : netherQueries) {
            sb.append(",\n");
            Climate.TargetPoint tp = Climate.target(q[0], q[1], q[2], q[3], q[4], q[5]);
            String biome = nether.findValue(tp).identifier().toString();
            sb.append("    {\"dim\":\"nether\",\"point\":[")
                .append(tp.temperature()).append(',')
                .append(tp.humidity()).append(',')
                .append(tp.continentalness()).append(',')
                .append(tp.erosion()).append(',')
                .append(tp.depth()).append(',')
                .append(tp.weirdness())
                .append("],\"biome\":\"").append(biome).append("\"}");
        }
        sb.append("\n  ]");
    }
}
