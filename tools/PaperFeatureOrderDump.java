// Dumps Paper 26.3 Overworld FeatureSorter per-step ordered placed-feature lists.
// Usage: PaperFeatureOrderDump <overworld|the_nether|the_end>
import java.util.List;
import java.util.stream.Stream;
import net.minecraft.SharedConstants;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.LayeredRegistryAccess;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.RegistryLayer;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.repository.PackRepository;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.server.packs.resources.CloseableResourceManager;
import net.minecraft.server.packs.resources.MultiPackResourceManager;
import net.minecraft.tags.TagLoader;
import net.minecraft.util.Util;
import net.minecraft.world.level.biome.BiomeSource;
import net.minecraft.world.level.biome.FeatureSorter;
import net.minecraft.world.level.biome.MultiNoiseBiomeSource;
import net.minecraft.world.level.biome.MultiNoiseBiomeSourceParameterList;
import net.minecraft.world.level.biome.MultiNoiseBiomeSourceParameterLists;
import net.minecraft.world.level.biome.TheEndBiomeSource;
import net.minecraft.world.level.levelgen.NoiseBasedChunkGenerator;
import net.minecraft.world.level.levelgen.NoiseGeneratorSettings;
import net.minecraft.world.level.levelgen.placement.PlacedFeature;
import java.util.function.Function;

public class PaperFeatureOrderDump {
    public static void main(String[] args) throws Exception {
        String dim = args.length > 0 ? args[0] : "overworld";
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        PackRepository packRepo = ServerPacksSource.createVanillaTrustedRepository();
        packRepo.reload();
        packRepo.setSelected(List.of("vanilla"));
        CloseableResourceManager resources = new MultiPackResourceManager(
            PackType.SERVER_DATA, packRepo.openAllSelected()
        );
        LayeredRegistryAccess<RegistryLayer> initialLayers = RegistryLayer.createRegistryAccess();
        List<Registry.PendingTags<?>> staticTags = TagLoader.loadTagsForExistingRegistries(
            resources, initialLayers.getLayer(RegistryLayer.STATIC)
        );
        RegistryAccess.Frozen worldLoadContext = initialLayers.getAccessForLoading(RegistryLayer.WORLD);
        List<HolderLookup.RegistryLookup<?>> worldContextRegistries =
            TagLoader.buildUpdatedLookups(worldLoadContext, staticTags);
        RegistryAccess.Frozen loadedWorld = RegistryDataLoader.load(
            resources, worldContextRegistries, RegistryDataLoader.WORLD_REGISTRIES, Util.backgroundExecutor()
        ).join();
        List<HolderLookup.RegistryLookup<?>> dimContextRegistries = Stream.concat(
            worldContextRegistries.stream(), loadedWorld.listRegistries()
        ).toList();
        RegistryAccess.Frozen loadedDims = RegistryDataLoader.load(
            resources, dimContextRegistries, RegistryDataLoader.DIMENSION_REGISTRIES, Util.backgroundExecutor()
        ).join();
        staticTags.forEach(Registry.PendingTags::apply);
        LayeredRegistryAccess<RegistryLayer> layers = initialLayers.replaceFrom(
            RegistryLayer.WORLD, loadedWorld, loadedDims
        );
        RegistryAccess.Frozen registryAccess = layers.compositeAccess();

        BiomeSource biomeSource;
        switch (dim) {
            case "overworld", "minecraft:overworld" -> biomeSource = MultiNoiseBiomeSource.createFromPreset(
                registryAccess.lookupOrThrow(Registries.MULTI_NOISE_BIOME_SOURCE_PARAMETER_LIST)
                    .getOrThrow(MultiNoiseBiomeSourceParameterLists.OVERWORLD)
            );
            case "the_nether", "nether", "minecraft:the_nether" -> biomeSource = MultiNoiseBiomeSource.createFromPreset(
                registryAccess.lookupOrThrow(Registries.MULTI_NOISE_BIOME_SOURCE_PARAMETER_LIST)
                    .getOrThrow(MultiNoiseBiomeSourceParameterLists.NETHER)
            );
            case "the_end", "end", "minecraft:the_end" -> biomeSource = TheEndBiomeSource.create(registryAccess.lookupOrThrow(Registries.BIOME));
            default -> throw new IllegalArgumentException("dim: " + dim);
        }
        var settingsHolder = registryAccess.lookupOrThrow(Registries.NOISE_SETTINGS)
            .getOrThrow(NoiseGeneratorSettings.OVERWORLD);
        NoiseBasedChunkGenerator gen = new NoiseBasedChunkGenerator(biomeSource, settingsHolder);
        Registry<PlacedFeature> pfRegistry = registryAccess.lookupOrThrow(Registries.PLACED_FEATURE);
        List<FeatureSorter.StepFeatureData> steps = FeatureSorter.buildFeaturesPerStep(
            List.copyOf(biomeSource.possibleBiomes()),
            b -> b.value().getGenerationSettings().features(),
            true
        );
        StringBuilder sb = new StringBuilder();
        for (int s = 0; s < steps.size(); s++) {
            List<PlacedFeature> features = steps.get(s).features();
            for (int i = 0; i < features.size(); i++) {
                var key = pfRegistry.getResourceKey(features.get(i)).map(k -> k.identifier().toString()).orElse("?");
                sb.append(s).append('\t').append(i).append('\t').append(key).append('\n');
            }
        }
        System.out.print(sb);
    }
}
