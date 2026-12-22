// Generates a single Overworld terrain chunk (biomes + noise + aquifer + material surface)
// using Paper 26.3's vanilla NoiseBasedChunkGenerator pipeline and dumps the exact
// block state IDs (`Block.getId`) into a binary file for 1:1 parity testing against ZCraft.
//
// Usage (from repo root):
//   JAVA_HOME=/Library/Java/JavaVirtualMachines/microsoft-25.jdk/Contents/Home
//   CP="Paper/paper-server/build/tmp/macheRemapJar/unsigned-server.jar:$(find ~/.gradle/caches/modules-2 -name '*.jar' | tr '\n' ':')"
//   "$JAVA_HOME/bin/javac" -nowarn -cp "$CP" -d /tmp/chunkdump tools/ChunkTerrainDump.java
//   "$JAVA_HOME/bin/java" -cp "/tmp/chunkdump:$CP" ChunkTerrainDump <seed> <chunkX> <chunkZ> <out.bin>

import java.io.BufferedOutputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Set;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderGetter;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.SectionPos;
import net.minecraft.core.registries.Registries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.biome.BiomeManager;
import net.minecraft.world.level.biome.BiomeResolver;
import net.minecraft.world.level.biome.Biomes;
import net.minecraft.world.level.biome.MultiNoiseBiomeSource;
import net.minecraft.world.level.biome.MultiNoiseBiomeSourceParameterList;
import net.minecraft.world.level.biome.MultiNoiseBiomeSourceParameterLists;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.LevelChunkSection;
import net.minecraft.world.level.chunk.PalettedContainer;
import net.minecraft.world.level.chunk.PalettedContainerFactory;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.Strategy;
import net.minecraft.world.level.chunk.UpgradeData;
import net.minecraft.world.level.levelgen.Aquifer;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.levelgen.NoiseBasedChunkGenerator;
import net.minecraft.world.level.levelgen.NoiseChunk;
import net.minecraft.world.level.levelgen.NoiseGeneratorSettings;
import net.minecraft.world.level.levelgen.NoiseSettings;
import net.minecraft.world.level.levelgen.RandomState;
import net.minecraft.world.level.levelgen.WorldGenerationContext;
import net.minecraft.world.level.levelgen.blending.Blender;
import net.minecraft.world.level.levelgen.densityfunction.DensitySampler;
import net.minecraft.world.level.levelgen.densityfunction.DensityVolume;
import net.minecraft.world.level.levelgen.densityfunction.ScopedDensityBuffer;
import net.minecraft.world.level.levelgen.material.rule.MaterialRule;
import net.minecraft.world.level.levelgen.synth.NormalNoise;

public class ChunkTerrainDump {
    public static void main(String[] args) throws IOException {
        if (args.length < 4) {
            System.err.println("Usage: ChunkTerrainDump <seed> <chunkX> <chunkZ> <out.bin>");
            System.exit(2);
        }
        long seed = Long.parseLong(args[0]);
        int chunkX = Integer.parseInt(args[1]);
        int chunkZ = Integer.parseInt(args[2]);
        Path outPath = Path.of(args[3]);

        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();

        HolderLookup.Provider registries = VanillaRegistries.createWorldLookup();
        HolderGetter<NormalNoise> noiseGetter = registries.lookupOrThrow(Registries.NOISE);
        HolderLookup.RegistryLookup<Biome> biomeLookup = registries.lookupOrThrow(Registries.BIOME);
        HolderLookup.RegistryLookup<NoiseGeneratorSettings> settingsLookup =
            registries.lookupOrThrow(Registries.NOISE_SETTINGS);
        HolderLookup.RegistryLookup<MultiNoiseBiomeSourceParameterList> paramListLookup =
            registries.lookupOrThrow(Registries.MULTI_NOISE_BIOME_SOURCE_PARAMETER_LIST);

        Holder<NoiseGeneratorSettings> settingsHolder =
            settingsLookup.getOrThrow(NoiseGeneratorSettings.OVERWORLD);
        NoiseGeneratorSettings settings = settingsHolder.value();
        NoiseSettings noiseSettings = settings.noiseSettings();
        int minY = noiseSettings.minY();
        int height = noiseSettings.height();

        MultiNoiseBiomeSource biomeSource = MultiNoiseBiomeSource.createFromPreset(
            paramListLookup.getOrThrow(MultiNoiseBiomeSourceParameterLists.OVERWORLD)
        );
        NoiseBasedChunkGenerator generator = new NoiseBasedChunkGenerator(biomeSource, settingsHolder);
        RandomState randomState = RandomState.create(noiseGetter, seed, settings);

        // Build PalettedContainerFactory from HolderLookup<Biome>
        var biomeHolders = biomeLookup.listElements().map(h -> (Holder<Biome>) h).toList();
        net.minecraft.core.IdMap<Holder<Biome>> biomeIdMap = new net.minecraft.core.IdMap<>() {
            @Override
            public int getId(Holder<Biome> value) {
                for (int i = 0; i < biomeHolders.size(); i++) {
                    if (biomeHolders.get(i).equals(value)) return i;
                }
                return 0;
            }
            @Override
            public Holder<Biome> byId(int index) {
                return biomeHolders.get(index);
            }
            @Override
            public int size() {
                return biomeHolders.size();
            }
            @Override
            public java.util.Iterator<Holder<Biome>> iterator() {
                return biomeHolders.iterator();
            }
        };
        Strategy<BlockState> blockStrategy = Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY);
        Strategy<Holder<Biome>> biomeStrategy = Strategy.createForBiomes(biomeIdMap);
        Holder<Biome> plains = biomeLookup.getOrThrow(Biomes.PLAINS);
        PalettedContainerFactory containerFactory = new PalettedContainerFactory(
            blockStrategy,
            Blocks.AIR.defaultBlockState(),
            PalettedContainer.codecRW(BlockState.CODEC, blockStrategy, Blocks.AIR.defaultBlockState()),
            biomeStrategy,
            plains,
            null
        );

        LevelHeightAccessor heightAccessor = LevelHeightAccessor.create(minY, height);
        ChunkPos chunkPos = new ChunkPos(chunkX, chunkZ);
        ProtoChunk chunk = new ProtoChunk(chunkPos, UpgradeData.EMPTY, heightAccessor, containerFactory, null);

        Aquifer.FluidStatus lavaStatus = new Aquifer.FluidStatus(-54, Blocks.LAVA.defaultBlockState());
        Aquifer.FluidStatus seaStatus = new Aquifer.FluidStatus(settings.seaLevel(), settings.defaultFluid());
        Aquifer.FluidPicker fluidPicker = (x, y, z) ->
            y < Math.min(-54, settings.seaLevel()) ? lavaStatus : seaStatus;

        DensityVolume volume = new DensityVolume(
            16, height, 16, chunkPos.getMinBlockX(), minY, chunkPos.getMinBlockZ()
        );

        try (NoiseChunk noiseChunk = new NoiseChunk(
            randomState, null, settings, fluidPicker, Blender.empty(), volume
        )) {
            // 1. Fill biomes
            BiomeResolver biomeResolver = biomeSource.createResolver(
                settings.noiseRouter().createClimateSampler(noiseChunk.cachingSamplers())
            );
            chunk.fillBiomesFromNoise(biomeResolver);

            // 2. Fill noise + aquifer (exact NoiseBasedChunkGenerator.doFill)
            Heightmap oceanFloor = chunk.getOrCreateHeightmapUnprimed(Heightmap.Types.OCEAN_FLOOR_WG);
            Heightmap worldSurface = chunk.getOrCreateHeightmapUnprimed(Heightmap.Types.WORLD_SURFACE_WG);
            Aquifer aquifer = noiseChunk.aquifer();
            DensitySampler.Bound finalDensity =
                noiseChunk.cachingSamplers().get(settings.noiseRouter().finalDensity());

            try (ScopedDensityBuffer densityBuffer = finalDensity.sampleVolume(volume)) {
                for (int z = 0; z < volume.sizeZ(); z++) {
                    int blockZ = volume.blockZ(z);
                    for (int x = 0; x < volume.sizeX(); x++) {
                        int blockX = volume.blockX(x);
                        for (int y = volume.sizeY() - 1; y >= 0; y--) {
                            int blockY = volume.blockY(y);
                            LevelChunkSection section = chunk.getSection(chunk.getSectionIndex(blockY));
                            float density = densityBuffer.get(volume.indexUnchecked(x, y, z));
                            BlockState state = aquifer.computeSubstance(blockX, blockY, blockZ, density);
                            if (state == null) {
                                state = settings.defaultBlock();
                            }
                            if (state != Blocks.AIR.defaultBlockState()) {
                                section.setBlockState(x, SectionPos.sectionRelative(blockY), z, state, false);
                                oceanFloor.update(x, blockY, z, state);
                                worldSurface.update(x, blockY, z, state);
                            }
                        }
                    }
                }
            }

            // 3. Build surface (exact NoiseBasedChunkGenerator.buildSurface)
            BiomeManager biomeManager = new BiomeManager(
                (qx, qy, qz) -> biomeResolver.getNoiseBiome(qx, qy, qz),
                BiomeManager.obfuscateSeed(seed)
            );
            WorldGenerationContext genCtx = new WorldGenerationContext(generator, heightAccessor);
            MaterialRule materialRule = settings.materialRule().value();
            Set<Holder<Biome>> possibleBiomes = biomeSource.possibleBiomes();
            randomState.surfaceSystem().buildSurface(
                randomState, biomeManager, genCtx, chunk, noiseChunk, materialRule, possibleBiomes
            );

            // Diagnostic summary
            int wx0 = chunkPos.getMinBlockX();
            int wz0 = chunkPos.getMinBlockZ();
            float fd0 = noiseChunk.cachingSamplers().sampleValue(settings.noiseRouter().finalDensity(), wx0, 64, wz0);
            float temp0 = noiseChunk.cachingSamplers().sampleValue(settings.noiseRouter().temperature(), wx0, 64, wz0);
            float cont0 = noiseChunk.cachingSamplers().sampleValue(settings.noiseRouter().continents(), wx0, 64, wz0);
            float prelim0 = noiseChunk.cachingSamplers().sampleValue(settings.noiseRouter().chunkSurfaceLevel(), wx0, 0, wz0);
            System.out.printf(
                "Paper 26.3 seed=%d chunk=(%d,%d) @(%d,64,%d): final_density=%.6f temp=%.6f cont=%.6f prelim=%.2f%n",
                seed, chunkX, chunkZ, wx0, wz0, fd0, temp0, cont0, prelim0
            );
        }

        // Write binary output:
        // header: i64 seed, i32 chunkX, i32 chunkZ, i32 minY, i32 height (24 bytes LE)
        // body: u32[height * 16 * 16] indexed by ((y - minY) * 16 + z) * 16 + x (LE)
        int totalBlocks = height * 16 * 16;
        ByteBuffer buf = ByteBuffer.allocate(24 + totalBlocks * 4).order(ByteOrder.LITTLE_ENDIAN);
        buf.putLong(seed);
        buf.putInt(chunkX);
        buf.putInt(chunkZ);
        buf.putInt(minY);
        buf.putInt(height);

        BlockPos.MutableBlockPos mpos = new BlockPos.MutableBlockPos();
        int solid = 0, water = 0, air = 0;
        for (int dy = 0; dy < height; dy++) {
            int y = minY + dy;
            for (int lz = 0; lz < 16; lz++) {
                for (int lx = 0; lx < 16; lx++) {
                    BlockState st = chunk.getBlockState(mpos.set(lx, y, lz));
                    int id = Block.getId(st);
                    buf.putInt(id);
                    if (id == 0) air++;
                    else if (st.is(Blocks.WATER)) water++;
                    else solid++;
                }
            }
        }

        if (outPath.getParent() != null) {
            Files.createDirectories(outPath.getParent());
        }
        Files.write(outPath, buf.array());
        System.out.printf("Wrote %s (%d bytes): solid=%d water=%d air=%d%n", outPath, buf.capacity(), solid, water, air);
    }
}
