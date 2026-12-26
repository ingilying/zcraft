// Standalone Paper/Vanilla 26.3 full-pipeline Overworld chunk generator (NO DedicatedServer,
// NO network, NO eula.txt / server.properties, NO Nether / End / tick loop).
//
// Runs the exact vanilla stages directly via `NoiseBasedChunkGenerator`:
//   1. `createStructures` (STRUCTURE_STARTS)
//   2. `createReferences` (STRUCTURE_REFERENCES)
//   3. `fillBiomesFromNoise` (BIOMES)
//   4. `buildTerrain` (NOISE + AQUIFER + SURFACE + CARVERS)
//   5. `applyBiomeDecoration` (FEATURES: ores, rock blobs, trees, vegetation, structures, etc.)
//
// Usage:
//   PaperFullWorldgenDump <overworld|the_nether|the_end> <seed> <out.bin> <cx1,cz1> [cx2,cz2 ...]
//
// Binary output format (little-endian):
//   Header: i64 seed, i32 minY, i32 height, i32 chunkCount (20 bytes)
//   For each chunk:
//     i32 chunkX, i32 chunkZ (8 bytes)
//     u32[height * 16 * 16] block state IDs (`Block.getId`) indexed by ((y - minY) * 16 + z) * 16 + x

import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.EnumSet;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.function.Predicate;
import java.util.stream.Stream;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.LayeredRegistryAccess;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.particles.ParticleOptions;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.ResourceKey;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.RegistryLayer;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.repository.PackRepository;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.server.packs.resources.CloseableResourceManager;
import net.minecraft.server.packs.resources.MultiPackResourceManager;
import net.minecraft.sounds.SoundEvent;
import net.minecraft.sounds.SoundSource;
import net.minecraft.tags.TagLoader;
import net.minecraft.util.RandomSource;
import net.minecraft.util.Util;
import net.minecraft.util.datafix.DataFixers;
import net.minecraft.world.DifficultyInstance;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.flag.FeatureFlagSet;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.StructureManager;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.biome.BiomeManager;
import net.minecraft.world.level.biome.BiomeResolver;
import net.minecraft.world.level.biome.BiomeSource;
import net.minecraft.world.level.biome.MultiNoiseBiomeSource;
import net.minecraft.world.level.biome.MultiNoiseBiomeSourceParameterList;
import net.minecraft.world.level.biome.MultiNoiseBiomeSourceParameterLists;
import net.minecraft.world.level.biome.TheEndBiomeSource;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.EntityBlock;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.border.WorldBorder;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.ChunkGeneratorStructureState;
import net.minecraft.world.level.chunk.ChunkSource;
import net.minecraft.world.level.chunk.PalettedContainerFactory;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.UpgradeData;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.dimension.DimensionType;
import net.minecraft.world.level.dimension.BuiltinDimensionTypes;
import net.minecraft.world.level.entity.EntityTypeTest;
import net.minecraft.world.level.gameevent.GameEvent;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.levelgen.LegacyRandomSource;
import net.minecraft.world.level.levelgen.NoiseBasedChunkGenerator;
import net.minecraft.world.level.levelgen.NoiseGeneratorSettings;
import net.minecraft.world.level.levelgen.NoiseSettings;
import net.minecraft.world.level.levelgen.RandomState;
import net.minecraft.world.level.levelgen.WorldOptions;
import net.minecraft.world.level.levelgen.blending.Blender;
import net.minecraft.world.level.levelgen.structure.templatesystem.StructureTemplateManager;
import net.minecraft.world.level.lighting.LevelLightEngine;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.storage.LevelData;
import net.minecraft.world.level.storage.LevelStorageSource;
import net.minecraft.world.phys.AABB;
import net.minecraft.world.phys.Vec3;
import net.minecraft.world.ticks.BlackholeTickAccess;
import net.minecraft.world.ticks.LevelTickAccess;
import org.jspecify.annotations.Nullable;

public class PaperFullWorldgenDump {
    static RegistryAccess.Frozen loadRegistries(CloseableResourceManager resources) {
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
        return layers.compositeAccess();
    }

    public static void main(String[] args) throws Exception {
        if (args.length < 4) {
            System.err.println("Usage: PaperFullWorldgenDump <overworld|the_nether|the_end> <seed> <out.bin> <cx1,cz1> [cx2,cz2 ...]");
            System.exit(2);
        }
        String dimArg = args[0].trim();
        long seed = Long.parseLong(args[1]);
        Path outPath = Path.of(args[2]);
        List<ChunkPos> targets = new ArrayList<>();
        for (int i = 3; i < args.length; i++) {
            String[] parts = args[i].split(",");
            targets.add(new ChunkPos(Integer.parseInt(parts[0].trim()), Integer.parseInt(parts[1].trim())));
        }

        long t0 = System.currentTimeMillis();
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        if (System.getenv("ZCRAFT_TREE_TRACE") != null) {
            System.err.println("J TreeFeature from " + net.minecraft.world.level.levelgen.feature.TreeFeature.class.getProtectionDomain().getCodeSource().getLocation());
        }

        // 1. Load vanilla 26.3 datapack registries + tags directly (no DedicatedServer!)
        PackRepository packRepo = ServerPacksSource.createVanillaTrustedRepository();
        packRepo.reload();
        packRepo.setSelected(List.of("vanilla"));
        CloseableResourceManager resources = new MultiPackResourceManager(
            PackType.SERVER_DATA, packRepo.openAllSelected()
        );

        RegistryAccess.Frozen registryAccess = loadRegistries(resources);

        // 2. Build dimension-specific NoiseBasedChunkGenerator + RandomState + StructureTemplateManager
        ResourceKey<NoiseGeneratorSettings> settingsKey;
        ResourceKey<DimensionType> dimTypeKey;
        ResourceKey<Level> levelKey;
        BiomeSource biomeSource;
        switch (dimArg) {
            case "overworld", "minecraft:overworld" -> {
                settingsKey = NoiseGeneratorSettings.OVERWORLD;
                dimTypeKey = BuiltinDimensionTypes.OVERWORLD;
                levelKey = Level.OVERWORLD;
                biomeSource = MultiNoiseBiomeSource.createFromPreset(
                    registryAccess
                        .lookupOrThrow(Registries.MULTI_NOISE_BIOME_SOURCE_PARAMETER_LIST)
                        .getOrThrow(MultiNoiseBiomeSourceParameterLists.OVERWORLD)
                );
            }
            case "the_nether", "nether", "minecraft:the_nether" -> {
                settingsKey = NoiseGeneratorSettings.NETHER;
                dimTypeKey = BuiltinDimensionTypes.NETHER;
                levelKey = Level.NETHER;
                biomeSource = MultiNoiseBiomeSource.createFromPreset(
                    registryAccess
                        .lookupOrThrow(Registries.MULTI_NOISE_BIOME_SOURCE_PARAMETER_LIST)
                        .getOrThrow(MultiNoiseBiomeSourceParameterLists.NETHER)
                );
            }
            case "the_end", "end", "minecraft:the_end" -> {
                settingsKey = NoiseGeneratorSettings.END;
                dimTypeKey = BuiltinDimensionTypes.END;
                levelKey = Level.END;
                biomeSource = TheEndBiomeSource.create(registryAccess.lookupOrThrow(Registries.BIOME));
            }
            default -> throw new IllegalArgumentException("Unsupported dimension: " + dimArg);
        }

        Holder<NoiseGeneratorSettings> settingsHolder = registryAccess
            .lookupOrThrow(Registries.NOISE_SETTINGS)
            .getOrThrow(settingsKey);
        NoiseGeneratorSettings settings = settingsHolder.value();
        DimensionType dimType = registryAccess
            .lookupOrThrow(Registries.DIMENSION_TYPE)
            .getOrThrow(dimTypeKey)
            .value();
        int minY = dimType.minY();
        int height = dimType.height();

        NoiseBasedChunkGenerator generator = new NoiseBasedChunkGenerator(biomeSource, settingsHolder);
        RandomState randomState = RandomState.create(
            registryAccess.lookupOrThrow(Registries.NOISE), seed, settings
        );
        ChunkGeneratorStructureState structureState = generator.createState(
            registryAccess.lookupOrThrow(Registries.STRUCTURE_SET), randomState, seed
        );
        PalettedContainerFactory containerFactory = PalettedContainerFactory.create(registryAccess);

        Path tmpStorage = Files.createTempDirectory("zcraft_paper_tpl_");
        LevelStorageSource.LevelStorageAccess storageAccess =
            LevelStorageSource.createDefault(tmpStorage).createAccess("tmp");
        StructureTemplateManager templateManager = new StructureTemplateManager(
            resources,
            storageAccess,
            DataFixers.getDataFixer(),
            registryAccess.lookupOrThrow(Registries.BLOCK)
        );

        // 3. Collect required chunk neighborhoods:
        //    - FEATURES (applyBiomeDecoration): 3x3 around each target (neighbors can spill into target)
        //    - TERRAIN + BIOMES + REFERENCES: 5x5 around each target (features write up to +-1 chunk)
        //    - STRUCTURE_STARTS: +-8 around each REFERENCES chunk (createReferences scans +-8)
        Set<ChunkPos> featureChunks = new HashSet<>();
        Set<ChunkPos> terrainChunks = new HashSet<>();
        Set<ChunkPos> biomeChunks = new HashSet<>();
        Set<ChunkPos> structureStartChunks = new HashSet<>();
        for (ChunkPos t : targets) {
            for (int dz = -1; dz <= 1; dz++) {
                for (int dx = -1; dx <= 1; dx++) {
                    featureChunks.add(new ChunkPos(t.x() + dx, t.z() + dz));
                }
            }
            for (int dz = -2; dz <= 2; dz++) {
                for (int dx = -2; dx <= 2; dx++) {
                    ChunkPos c = new ChunkPos(t.x() + dx, t.z() + dz);
                    terrainChunks.add(c);
                    for (int sz = -8; sz <= 8; sz++) {
                        for (int sx = -8; sx <= 8; sx++) {
                            structureStartChunks.add(new ChunkPos(c.x() + sx, c.z() + sz));
                        }
                    }
                }
            }
            for (int dz = -3; dz <= 3; dz++) {
                for (int dx = -3; dx <= 3; dx++) {
                    biomeChunks.add(new ChunkPos(t.x() + dx, t.z() + dz));
                }
            }
        }

        StandaloneWorldGenLevel genLevel = new StandaloneWorldGenLevel(
            seed, minY, height, settings.seaLevel(), dimType, registryAccess, containerFactory
        );
        StructureManager structureManager = new StructureManager(
            genLevel, new WorldOptions(seed, true, false), null
        );

        // Stage A: STRUCTURE_STARTS
        for (ChunkPos cp : structureStartChunks) {
            ProtoChunk chunk = genLevel.getOrCreateProtoChunk(cp);
            generator.createStructures(
                registryAccess, structureState, structureManager, chunk, templateManager, levelKey
            );
            chunk.setPersistedStatus(ChunkStatus.STRUCTURE_STARTS);
        }

        // Stage B: STRUCTURE_REFERENCES + BIOMES
        for (ChunkPos cp : terrainChunks) {
            ProtoChunk chunk = genLevel.getOrCreateProtoChunk(cp);
            generator.createReferences(genLevel, structureManager, chunk);
            chunk.setPersistedStatus(ChunkStatus.STRUCTURE_REFERENCES);
        }
        for (ChunkPos cp : biomeChunks) {
            ProtoChunk chunk = genLevel.getOrCreateProtoChunk(cp);
            generator.createBiomes(randomState, Blender.empty(), structureManager, chunk).join();
            chunk.setPersistedStatus(ChunkStatus.BIOMES);
        }

        // Stage C: TERRAIN (NOISE + AQUIFER + SURFACE + CARVERS)
        for (ChunkPos cp : terrainChunks) {
            ProtoChunk chunk = genLevel.getOrCreateProtoChunk(cp);
            Set<Holder<Biome>> possibleBiomes = new HashSet<>();
            for (int dz = -1; dz <= 1; dz++) {
                for (int dx = -1; dx <= 1; dx++) {
                    ProtoChunk n = genLevel.getChunkIfPresent(cp.x() + dx, cp.z() + dz);
                    if (n != null) {
                        n.collectBiomesInPalette(possibleBiomes);
                    }
                }
            }
            generator.buildTerrain(
                chunk,
                Blender.empty(),
                randomState,
                structureManager,
                genLevel.getBiomeManager(),
                null,
                possibleBiomes
            ).join();
            Heightmap.primeHeightmaps(
                chunk,
                EnumSet.of(
                    Heightmap.Types.MOTION_BLOCKING,
                    Heightmap.Types.MOTION_BLOCKING_NO_LEAVES,
                    Heightmap.Types.OCEAN_FLOOR,
                    Heightmap.Types.WORLD_SURFACE
                )
            );
            chunk.setPersistedStatus(ChunkStatus.TERRAIN);
        }

        // Stage D: FEATURES (ores, rock blobs, trees, vegetation, structures, etc.)
        boolean staged = Boolean.getBoolean("zcraft.staged");
        List<ChunkPos> sortedFeatures = new ArrayList<>(featureChunks);
        sortedFeatures.sort((a, b) -> {
            // Reproduce the manager's decoration order for batched requests only.
            if (staged) {
                int phase = Integer.compare(Math.floorMod(a.z(), 3) * 3 + Math.floorMod(a.x(), 3),
                                            Math.floorMod(b.z(), 3) * 3 + Math.floorMod(b.x(), 3));
                if (phase != 0) return phase;
            }
            int cz = Integer.compare(a.z(), b.z());
            return cz != 0 ? cz : Integer.compare(a.x(), b.x());
        });
        for (ChunkPos cp : sortedFeatures) {
            ProtoChunk chunk = genLevel.getOrCreateProtoChunk(cp);
            generator.applyBiomeDecoration(genLevel, chunk, structureManager);
        }

        // 4. Write binary output
        int blocksPerChunk = height * 16 * 16;
        ByteBuffer buf = ByteBuffer.allocate(20 + targets.size() * (8 + blocksPerChunk * 4))
            .order(ByteOrder.LITTLE_ENDIAN);
        buf.putLong(seed);
        buf.putInt(minY);
        buf.putInt(height);
        buf.putInt(targets.size());

        BlockPos.MutableBlockPos mpos = new BlockPos.MutableBlockPos();
        for (ChunkPos cp : targets) {
            ProtoChunk chunk = genLevel.getOrCreateProtoChunk(cp);
            buf.putInt(cp.x());
            buf.putInt(cp.z());
            for (int dy = 0; dy < height; dy++) {
                int y = minY + dy;
                for (int lz = 0; lz < 16; lz++) {
                    for (int lx = 0; lx < 16; lx++) {
                        BlockState st = chunk.getBlockState(mpos.set(lx, y, lz));
                        buf.putInt(Block.getId(st));
                    }
                }
            }
        }

        if (outPath.getParent() != null) {
            Files.createDirectories(outPath.getParent());
        }
        Files.write(outPath, buf.array());
        storageAccess.close();
        resources.close();

        long elapsed = System.currentTimeMillis() - t0;
        System.out.printf(
            "PaperFullWorldgenDump: dim=%s seed=%d chunks=%d elapsed=%dms -> %s (%d bytes)%n",
            dimArg, seed, targets.size(), elapsed, outPath, buf.capacity()
        );
        System.exit(0);
    }

    /** Minimal in-memory `WorldGenLevel` backed by `ProtoChunk`s (zero DedicatedServer/network). */
    private static final class StandaloneWorldGenLevel implements WorldGenLevel {
        private final long seed;
        private final int minY;
        private final int height;
        private final int seaLevel;
        private final DimensionType dimType;
        private final RegistryAccess.Frozen registryAccess;
        private final PalettedContainerFactory containerFactory;
        private final Map<Long, ProtoChunk> chunks = new HashMap<>();
        private final BiomeManager biomeManager;
        private final RandomSource random;
        private final WorldBorder worldBorder = new WorldBorder();

        StandaloneWorldGenLevel(
            long seed,
            int minY,
            int height,
            int seaLevel,
            DimensionType dimType,
            RegistryAccess.Frozen registryAccess,
            PalettedContainerFactory containerFactory
        ) {
            this.seed = seed;
            this.minY = minY;
            this.height = height;
            this.seaLevel = seaLevel;
            this.dimType = dimType;
            this.registryAccess = registryAccess;
            this.containerFactory = containerFactory;
            this.random = new LegacyRandomSource(seed);
            this.biomeManager = new BiomeManager(this, BiomeManager.obfuscateSeed(seed));
        }

        ProtoChunk getOrCreateProtoChunk(ChunkPos pos) {
            return chunks.computeIfAbsent(pos.pack(), k -> new ProtoChunk(
                pos, UpgradeData.EMPTY, this, containerFactory, null
            ));
        }

        @Nullable ProtoChunk getChunkIfPresent(int cx, int cz) {
            return chunks.get(ChunkPos.pack(cx, cz));
        }

        @Override public long getSeed() { return seed; }
        @Override public int getMinY() { return minY; }
        @Override public int getHeight() { return height; }
        @Override public DimensionType dimensionType() { return dimType; }
        @Override public RegistryAccess registryAccess() { return registryAccess; }
        @Override public FeatureFlagSet enabledFeatures() { return FeatureFlags.DEFAULT_FLAGS; }
        @Override public BiomeManager getBiomeManager() { return biomeManager; }
        @Override public RandomSource getRandom() { return random; }
        @Override public WorldBorder getWorldBorder() { return worldBorder; }
        @Override public boolean isClientSide() { return false; }
        @Override public int getSeaLevel() { return seaLevel; }

        @Override
        public @Nullable ChunkAccess getChunk(int cx, int cz, ChunkStatus status, boolean create) {
            long key = ChunkPos.pack(cx, cz);
            ProtoChunk c = chunks.get(key);
            if (c == null && create) {
                c = getOrCreateProtoChunk(new ChunkPos(cx, cz));
            }
            return c;
        }

        @Override
        public boolean hasChunk(int cx, int cz) {
            return chunks.containsKey(ChunkPos.pack(cx, cz));
        }

        @Override
        public Holder<Biome> getUncachedNoiseBiome(int qx, int qy, int qz) {
            ProtoChunk c = getOrCreateProtoChunk(new ChunkPos(qx >> 2, qz >> 2));
            return c.getNoiseBiome(qx, qy, qz);
        }

        @Override
        public int getHeight(Heightmap.Types type, int x, int z) {
            ProtoChunk c = getChunkIfPresent(x >> 4, z >> 4);
            return c != null ? c.getHeight(type, x & 15, z & 15) + 1 : minY;
        }

        @Override
        public BlockState getBlockState(BlockPos pos) {
            if (isOutsideBuildHeight(pos)) return Blocks.VOID_AIR.defaultBlockState();
            ProtoChunk c = getChunkIfPresent(pos.getX() >> 4, pos.getZ() >> 4);
            return c != null ? c.getBlockState(pos) : Blocks.AIR.defaultBlockState();
        }

        @Override
        public FluidState getFluidState(BlockPos pos) {
            return getBlockState(pos).getFluidState();
        }

        @Override
        public boolean setBlock(BlockPos pos, BlockState state, int flags, int recursionLeft) {
            if (isOutsideBuildHeight(pos)) return false;
            ProtoChunk c = getChunkIfPresent(pos.getX() >> 4, pos.getZ() >> 4);
            if (c == null) return false;
            BlockState oldState = c.setBlockState(pos, state, flags);
            if (oldState != null && oldState.getBlock() != state.getBlock()) {
                c.removeBlockEntity(pos);
            }
            if (state.hasBlockEntity()) {
                CompoundTag tag = new CompoundTag();
                tag.putInt("x", pos.getX());
                tag.putInt("y", pos.getY());
                tag.putInt("z", pos.getZ());
                tag.putString("id", "DUMMY");
                c.setBlockEntityNbt(tag);
            }
            return true;
        }

        @Override
        public boolean removeBlock(BlockPos pos, boolean isMoving) {
            return setBlock(pos, Blocks.AIR.defaultBlockState(), 3);
        }

        @Override
        public boolean destroyBlock(BlockPos pos, boolean dropBlock, @Nullable Entity entity, int recursionLeft) {
            return setBlock(pos, Blocks.AIR.defaultBlockState(), 3);
        }

        @Override
        public boolean isStateAtPosition(BlockPos pos, Predicate<BlockState> predicate) {
            return predicate.test(getBlockState(pos));
        }

        @Override
        public boolean isFluidAtPosition(BlockPos pos, Predicate<FluidState> predicate) {
            return predicate.test(getFluidState(pos));
        }

        @Override
        public @Nullable BlockEntity getBlockEntity(BlockPos pos) {
            ProtoChunk c = getChunkIfPresent(pos.getX() >> 4, pos.getZ() >> 4);
            if (c == null) return null;
            BlockEntity be = c.getBlockEntity(pos);
            if (be != null) return be;
            CompoundTag tag = c.getBlockEntityNbt(pos);
            BlockState state = c.getBlockState(pos);
            if (tag != null && "DUMMY".equals(tag.getStringOr("id", "")) && state.hasBlockEntity()) {
                be = ((EntityBlock) state.getBlock()).newBlockEntity(pos, state);
                if (be != null) c.setBlockEntity(be);
                return be;
            }
            return null;
        }

        @Override public boolean addFreshEntity(Entity entity) { return true; }
        @Override public ServerLevel getLevel() { throw new UnsupportedOperationException("standalone worldgen"); }
        @Override public DifficultyInstance getCurrentDifficultyAt(BlockPos pos) { return new DifficultyInstance(net.minecraft.world.Difficulty.NORMAL, 0L, 0L, 0.0F); }
        @Override public ChunkSource getChunkSource() { throw new UnsupportedOperationException("standalone worldgen"); }
        @Override public LevelData getLevelData() { return null; }
        @Override public long getGameTime() { return 0L; }
        @Override public LevelTickAccess<Block> getBlockTicks() { return BlackholeTickAccess.emptyLevelList(); }
        @Override public LevelTickAccess<Fluid> getFluidTicks() { return BlackholeTickAccess.emptyLevelList(); }
        @Override public LevelLightEngine getLightEngine() { return LevelLightEngine.EMPTY; }
        @Override public net.minecraft.server.@Nullable MinecraftServer getServer() { return null; }
        @Override public long nextSubTickCount() { return 0L; }
        @Override public net.minecraft.world.attribute.EnvironmentAttributeReader environmentAttributes() { return net.minecraft.world.attribute.EnvironmentAttributeReader.EMPTY; }
        @Override public int getSkyDarken() { return 0; }
        @Override public List<Entity> getEntities(@Nullable Entity except, AABB box, Predicate<? super Entity> predicate) { return List.of(); }
        @Override public <T extends Entity> List<T> getEntities(EntityTypeTest<Entity, T> test, AABB box, Predicate<? super T> predicate) { return List.of(); }
        @Override public List<? extends Player> players() { return List.of(); }
        @Override public void playSound(@Nullable Entity source, BlockPos pos, SoundEvent sound, SoundSource category, float volume, float pitch) {}
        @Override public void addParticle(ParticleOptions particle, double x, double y, double z, double xd, double yd, double zd) {}
        @Override public void levelEvent(@Nullable Entity source, int type, BlockPos pos, int data) {}
        @Override public void gameEvent(Holder<GameEvent> event, Vec3 pos, GameEvent.Context context) {}
    }
}
