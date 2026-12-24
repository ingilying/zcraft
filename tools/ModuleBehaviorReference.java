// Executes the Minecraft 26.3 classes supplied by the pinned Paper checkout.
import com.google.gson.Gson;
import com.google.gson.GsonBuilder;
import com.mojang.authlib.GameProfile;
import java.io.IOException;
import java.lang.reflect.Proxy;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.Map;
import java.util.HashMap;
import java.util.Objects;
import java.util.Collection;
import java.util.ArrayList;
import java.util.EnumSet;
import java.util.UUID;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.particles.ExplosionParticleInfo;
import net.minecraft.core.particles.ParticleOptions;
import net.minecraft.core.component.DataComponentInitializers;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.RegistryLayer;
import net.minecraft.sounds.SoundEvent;
import net.minecraft.sounds.SoundSource;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.server.packs.resources.MultiPackResourceManager;
import net.minecraft.tags.TagLoader;
import net.minecraft.tags.TagKey;
import net.minecraft.tags.FluidTags;
import net.minecraft.util.RandomSource;
import net.minecraft.util.Util;
import net.minecraft.util.random.WeightedList;
import net.minecraft.world.InteractionHand;
import net.minecraft.world.SimpleContainer;
import net.minecraft.world.TickRateManager;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.clock.ClockManager;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.effect.MobEffect;
import net.minecraft.world.effect.MobEffectInstance;
import net.minecraft.world.effect.MobEffects;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.ai.goal.Goal;
import net.minecraft.world.entity.ai.goal.GoalSelector;
import net.minecraft.world.entity.ai.goal.WrappedGoal;
import net.minecraft.world.entity.boss.enderdragon.EnderDragonPart;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.flag.FeatureFlagSet;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.item.context.BlockPlaceContext;
import net.minecraft.world.item.crafting.RecipeAccess;
import net.minecraft.world.level.ExplosionDamageCalculator;
import net.minecraft.world.level.GameType;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.LevelAccessor;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.border.WorldBorder;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.entity.HopperBlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.BlockStateProperties;
import net.minecraft.world.level.chunk.ChunkSource;
import net.minecraft.world.level.dimension.BuiltinDimensionTypes;
import net.minecraft.world.level.entity.LevelEntityGetter;
import net.minecraft.world.level.gameevent.GameEvent;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.saveddata.maps.MapId;
import net.minecraft.world.level.saveddata.maps.MapItemSavedData;
import net.minecraft.world.level.storage.LevelData;
import net.minecraft.world.phys.BlockHitResult;
import net.minecraft.world.phys.Vec3;
import net.minecraft.world.scores.Scoreboard;
import net.minecraft.world.ticks.LevelTickAccess;

class ModuleBehaviorReference {
    private static final int CHEST_SLOTS = 27;
    private static final Gson GSON = new GsonBuilder().serializeNulls().create();

    record Scenarios(List<TransformCase> transforms, List<HopperCase> hopper_pushes,
                     List<PlacementCase> placements, List<MiningCase> mining) {}
    record TransformCase(String tool, String block, String axis, String above, String face) {}
    record HopperCase(int source_count, int[] destination) {}
    record TransformResult(int state, int damage) {}
    record HopperResult(int source_count, int[] destination) {}
    record PlacementCase(String block, String existing, String face, double click_y, float yaw) {}
    record PlacementResult(boolean replace_clicked, int state) {}
    record MiningCase(String block, String tool, boolean airborne, boolean underwater, int haste, int fatigue) {}
    record MiningResult(float delta, boolean can_harvest) {}
    record EndProgression(int[] frameStates, List<Boolean> matches, Map<Long, List<int[]>> rings,
                          List<double[]> eyeVelocities) {}

    record Reference(List<TransformResult> transforms, List<HopperResult> hopper_pushes,
                     List<PlacementResult> placements, List<MiningResult> mining,
                     EndProgression endProgression, List<List<String>> goalTrace) {}

    private static final class ProbeGoal extends Goal {
        final String name;
        boolean enabled;

        ProbeGoal(String name, EnumSet<Goal.Flag> flags) {
            this.name = name;
            setFlags(flags);
        }

        @Override public boolean canUse() { return enabled; }
        @Override public boolean canContinueToUse() { return enabled; }
    }

    private static List<List<String>> goalTrace() {
        var selector = new GoalSelector();
        var stroll = new ProbeGoal("stroll", EnumSet.of(Goal.Flag.MOVE));
        var tempt = new ProbeGoal("tempt", EnumSet.of(Goal.Flag.MOVE, Goal.Flag.LOOK));
        var panic = new ProbeGoal("panic", EnumSet.of(Goal.Flag.MOVE));
        var look = new ProbeGoal("look", EnumSet.of(Goal.Flag.LOOK));
        selector.addGoal(8, stroll);
        selector.addGoal(2, tempt);
        selector.addGoal(1, panic);
        selector.addGoal(3, look);
        var trace = new ArrayList<List<String>>();
        for (boolean[] step : new boolean[][] {
            {true, false, false, false},
            {true, true, false, false},
            {true, true, true, false},
            {true, true, true, true},
            {true, false, false, true}
        }) {
            stroll.enabled = step[0];
            tempt.enabled = step[1];
            panic.enabled = step[2];
            look.enabled = step[3];
            selector.tick();
            trace.add(selector.getAvailableGoals().stream()
                .filter(WrappedGoal::isRunning)
                .map(wrapped -> ((ProbeGoal)wrapped.getGoal()).name)
                .sorted().toList());
        }
        selector.disableControlFlag(Goal.Flag.MOVE);
        selector.tick();
        trace.add(selector.getAvailableGoals().stream()
            .filter(WrappedGoal::isRunning)
            .map(wrapped -> ((ProbeGoal)wrapped.getGoal()).name)
            .sorted().toList());
        selector.enableControlFlag(Goal.Flag.MOVE);
        selector.tick();
        trace.add(selector.getAvailableGoals().stream()
            .filter(WrappedGoal::isRunning)
            .map(wrapped -> ((ProbeGoal)wrapped.getGoal()).name)
            .sorted().toList());
        return trace;
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        Scenarios scenarios = GSON.fromJson(Files.readString(Path.of(args[0])), Scenarios.class);
        var access = loadRegistries();
        var transformers = access.lookupOrThrow(Registries.BLOCK_TRANSFORMER);
        var transforms = scenarios.transforms().stream().map(scenario -> {
            var transformer = Objects.requireNonNull(transformers.getValue(Identifier.parse(scenario.tool())));
            var current = blockState(scenario.block());
            if (scenario.axis() != null) {
                current = current.setValue(BlockStateProperties.AXIS, Direction.Axis.byName(scenario.axis()));
            }
            var level = twoBlockLevel(current, blockState(scenario.above()));
            var face = Direction.byName(scenario.face());
            var random = RandomSource.create(42);
            // Evaluate the provider and face restriction before world updates and item use.
            for (var transform : transformer.transforms()) {
                if (!transform.disallowedFaces().contains(face)) {
                    var result = transform.blockStateProvider().value().getOptionalState(level, random, BlockPos.ZERO);
                    if (result != null) {
                        return new TransformResult(Block.getId(result), transform.itemDamagePerUse());
                    }
                }
            }
            return null;
        }).toList();
        var pushes = scenarios.hopper_pushes().stream().map(ModuleBehaviorReference::pushOne).toList();
        var level = new FixtureLevel(access);
        var placements = scenarios.placements().stream().map(scenario -> place(level, scenario)).toList();
        var mining = scenarios.mining().stream().map(scenario -> mine(level, scenario)).toList();
        System.out.println("ZCRAFT_REFERENCE " + GSON.toJson(new Reference(transforms, pushes, placements, mining, endProgression(level, access), goalTrace())));
    }

    private static EndProgression endProgression(FixtureLevel level, RegistryAccess access)
            throws ReflectiveOperationException {
        var base = Blocks.END_PORTAL_FRAME.defaultBlockState();
        var sides = List.of(Direction.SOUTH, Direction.NORTH, Direction.EAST, Direction.WEST);
        int[] frameStates = sides.stream().mapToInt(side -> Block.getId(
            base.setValue(BlockStateProperties.HORIZONTAL_FACING, side)
                .setValue(BlockStateProperties.EYE, true))).toArray();
        var interior = new BlockPos(-1, 50, 15);
        for (int offset = 0; offset < 3; offset++) {
            var positions = List.of(interior.offset(offset, 0, -1), interior.offset(offset, 0, 3),
                interior.offset(-1, 0, offset), interior.offset(3, 0, offset));
            for (int side = 0; side < positions.size(); side++) {
                level.blocks.put(positions.get(side), Block.stateById(frameStates[side]));
            }
        }
        level.blocks.put(interior.offset(-1, 0, -1), Blocks.STONE.defaultBlockState());
        level.blocks.put(interior, Blocks.OAK_PLANKS.defaultBlockState());
        var clicked = interior.offset(0, 0, -1);
        var changed = interior.offset(1, 0, -1);
        var shape = net.minecraft.world.level.block.EndPortalFrameBlock.getOrCreatePortalShape();
        var matches = new java.util.ArrayList<Boolean>();
        matches.add(shape.find(level, clicked) != null);
        for (var invalid : List.of(Blocks.AIR.defaultBlockState(), base
                .setValue(BlockStateProperties.HORIZONTAL_FACING, Direction.SOUTH),
                Block.stateById(frameStates[1]))) {
            level.blocks.put(changed, invalid);
            matches.add(shape.find(level, clicked) != null);
        }

        var source = net.minecraft.world.level.biome.MultiNoiseBiomeSource.createFromPreset(access
            .lookupOrThrow(Registries.MULTI_NOISE_BIOME_SOURCE_PARAMETER_LIST)
            .getOrThrow(net.minecraft.world.level.biome.MultiNoiseBiomeSourceParameterLists.OVERWORLD));
        var settings = access.lookupOrThrow(Registries.NOISE_SETTINGS)
            .getOrThrow(net.minecraft.world.level.levelgen.NoiseGeneratorSettings.OVERWORLD);
        var generator = new net.minecraft.world.level.levelgen.NoiseBasedChunkGenerator(source, settings);
        var sets = access.lookupOrThrow(Registries.STRUCTURE_SET);
        var strongholds = sets.getOrThrow(net.minecraft.world.level.levelgen.structure.BuiltinStructureSets.STRONGHOLDS);
        var placement = (net.minecraft.world.level.levelgen.structure.placement.ConcentricRingsStructurePlacement)
            strongholds.value().placement();
        Map<Long, List<int[]>> rings = new java.util.LinkedHashMap<>();
        for (long seed : new long[] {42, -42}) {
            var random = net.minecraft.world.level.levelgen.RandomState.create(
                access.lookupOrThrow(Registries.NOISE), seed, settings.value());
            var state = generator.createState(sets, random, seed);
            rings.put(seed, Objects.requireNonNull(state.getRingPositionsFor(placement)).stream()
                .map(pos -> new int[] {pos.x(), pos.z()}).toList());
        }

        var update = net.minecraft.world.entity.projectile.EyeOfEnder.class.getDeclaredMethod(
            "updateDeltaMovement", Vec3.class, Vec3.class, Vec3.class);
        update.setAccessible(true);
        var origin = new Vec3(-18.0, 64.0, -16.0);
        var velocities = new java.util.ArrayList<double[]>();
        for (var target : List.of(new Vec3(-18.0, 72.0, -28.0), new Vec3(-18.0, 0.0, -18.0))) {
            var velocity = (Vec3) update.invoke(null, Vec3.ZERO, origin, target);
            velocities.add(new double[] {velocity.x, velocity.y, velocity.z});
        }
        return new EndProgression(frameStates, matches, rings, velocities);
    }

    private static RegistryAccess.Frozen loadRegistries() {
        var repository = ServerPacksSource.createVanillaTrustedRepository();
        repository.reload();
        repository.setSelected(List.of("vanilla"));
        try (var resources = new MultiPackResourceManager(PackType.SERVER_DATA, repository.openAllSelected())) {
            var layers = RegistryLayer.createRegistryAccess();
            var tags = TagLoader.loadTagsForExistingRegistries(resources, layers.getLayer(RegistryLayer.STATIC));
            var context = TagLoader.buildUpdatedLookups(layers.getAccessForLoading(RegistryLayer.WORLD), tags);
            var registries = RegistryDataLoader.load(resources, context, RegistryDataLoader.WORLD_REGISTRIES,
                Util.backgroundExecutor()).join();
            tags.forEach(Registry.PendingTags::apply);
            var access = layers.replaceFrom(RegistryLayer.WORLD, registries).compositeAccess();
            BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(access)
                .forEach(DataComponentInitializers.PendingComponents::apply);
            return access;
        }
    }

    private static BlockState blockState(String name) {
        return BuiltInRegistries.BLOCK.getOptional(Identifier.parse(name)).orElseThrow().defaultBlockState();
    }

    private static LevelAccessor twoBlockLevel(BlockState current, BlockState above) {
        return (LevelAccessor) Proxy.newProxyInstance(LevelAccessor.class.getClassLoader(),
            new Class<?>[] {LevelAccessor.class}, (proxy, method, args) -> {
                if (method.getName().equals("getBlockState")) {
                    if (BlockPos.ZERO.equals(args[0])) {
                        return current;
                    }
                    if (BlockPos.ZERO.above().equals(args[0])) {
                        return above;
                    }
                }
                throw new UnsupportedOperationException(method.getName());
            });
    }

    private static HopperResult pushOne(HopperCase scenario) {
        var chest = new SimpleContainer(CHEST_SLOTS);
        for (int slot = 0; slot < scenario.destination().length; slot++) {
            int count = scenario.destination()[slot];
            if (count > 0) {
                chest.setItem(slot, new ItemStack(Items.COBBLESTONE, count));
            }
        }
        var remainder = HopperBlockEntity.addItem(null, chest, new ItemStack(Items.COBBLESTONE), Direction.UP);
        int[] slots = new int[CHEST_SLOTS];
        for (int slot = 0; slot < slots.length; slot++) {
            slots[slot] = chest.getItem(slot).getCount();
        }
        return new HopperResult(scenario.source_count() - 1 + remainder.getCount(), slots);
    }

    private static PlacementResult place(FixtureLevel level, PlacementCase scenario) {
        level.clicked = blockState(scenario.existing());
        var player = new FixturePlayer(level);
        player.setYRot(scenario.yaw());
        var face = Direction.byName(scenario.face());
        var hit = new BlockHitResult(new Vec3(0.5, scenario.click_y(), 0.5), face, BlockPos.ZERO, false);
        var block = blockState(scenario.block()).getBlock();
        var context = new BlockPlaceContext(player, InteractionHand.MAIN_HAND,
            new ItemStack(block.asItem()), hit);
        var state = block.getStateForPlacement(context);
        return new PlacementResult(context.replacingClickedOnBlock(), Block.getId(Objects.requireNonNull(state)));
    }

    private static MiningResult mine(FixtureLevel level, MiningCase scenario) {
        var player = new FixturePlayer(level);
        player.airborne = scenario.airborne();
        player.underwater = scenario.underwater();
        player.haste = scenario.haste();
        player.fatigue = scenario.fatigue();
        if (scenario.tool() != null) {
            var item = BuiltInRegistries.ITEM.getOptional(Identifier.parse(scenario.tool())).orElseThrow();
            player.getInventory().setItem(0, new ItemStack(item));
        }
        var block = blockState(scenario.block());
        return new MiningResult(block.getDestroyProgress(player, level, BlockPos.ZERO),
            player.hasCorrectToolForDrops(block));
    }

    private static final class FixturePlayer extends Player {
        boolean airborne;
        boolean underwater;
        int haste;
        int fatigue;

        FixturePlayer(Level level) {
            super(level, new GameProfile(new UUID(0, 1), "Parity"));
        }

        @Override public GameType gameMode() { return GameType.SURVIVAL; }
        @Override public boolean onGround() { return !airborne; }
        @Override public boolean isEyeInFluid(TagKey<Fluid> tag) { return underwater && tag.equals(FluidTags.WATER); }
        @Override public boolean hasEffect(Holder<MobEffect> effect) { return getEffect(effect) != null; }
        @Override public MobEffectInstance getEffect(Holder<MobEffect> effect) {
            int level = effect.equals(MobEffects.HASTE) ? haste : effect.equals(MobEffects.MINING_FATIGUE) ? fatigue : 0;
            return level > 0 ? new MobEffectInstance(effect, 100, level - 1) : null;
        }
    }

    /** World reads needed by placement and mining with no chunk or entity simulation. */
    private static final class FixtureLevel extends Level {
        BlockState clicked = Blocks.AIR.defaultBlockState();
        final Map<BlockPos, BlockState> blocks = new HashMap<>();

        @Override public boolean hasChunk(int x, int z) { return true; }
        private final WorldBorder border = new WorldBorder();

        FixtureLevel(RegistryAccess access) {
            super(null, Level.OVERWORLD, access, access.lookupOrThrow(Registries.DIMENSION_TYPE)
                .getOrThrow(BuiltinDimensionTypes.OVERWORLD), false, false, 0, 0);
        }

        @Override public BlockState getBlockState(BlockPos pos) {
            return pos.equals(BlockPos.ZERO) ? clicked : blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState());
        }
        @Override public FluidState getFluidState(BlockPos pos) { return getBlockState(pos).getFluidState(); }
        @Override public boolean hasNeighborSignal(BlockPos pos) { return false; }
        @Override public FeatureFlagSet enabledFeatures() { return FeatureFlags.DEFAULT_FLAGS; }
        @Override public Holder<Biome> getUncachedNoiseBiome(int x, int y, int z) { throw unsupported(); }
        @Override public WorldBorder getWorldBorder() { return border; }
        @Override public List<? extends Player> players() { return List.of(); }
        @Override public LevelTickAccess<Block> getBlockTicks() { throw unsupported(); }
        @Override public LevelTickAccess<Fluid> getFluidTicks() { throw unsupported(); }
        @Override public int getSeaLevel() { return 63; }
        @Override public ChunkSource getChunkSource() { throw unsupported(); }
        @Override public String gatherChunkSourceStats() { throw unsupported(); }
        @Override public void setRespawnData(LevelData.RespawnData data) { throw unsupported(); }
        @Override public LevelData.RespawnData getRespawnData() { throw unsupported(); }
        @Override public Entity getEntity(int id) { throw unsupported(); }
        @Override public Collection<EnderDragonPart> dragonParts() { throw unsupported(); }
        @Override public TickRateManager tickRateManager() { throw unsupported(); }
        @Override public MapItemSavedData getMapData(MapId id) { throw unsupported(); }
        @Override public void destroyBlockProgress(int id, BlockPos pos, int progress) { throw unsupported(); }
        @Override public Scoreboard getScoreboard() { throw unsupported(); }
        @Override public RecipeAccess recipeAccess() { throw unsupported(); }
        @Override protected LevelEntityGetter<Entity> getEntities() { throw unsupported(); }
        @Override public ClockManager clockManager() { throw unsupported(); }
        @Override public EnvironmentAttributeSystem environmentAttributes() { throw unsupported(); }
        @Override public void sendBlockUpdated(BlockPos pos, BlockState old, BlockState state, int flags) { throw unsupported(); }
        @Override public void playSeededSound(Entity source, double x, double y, double z, Holder<SoundEvent> sound,
                SoundSource category, float volume, float pitch, long seed) { throw unsupported(); }
        @Override public void playSeededSound(Entity source, Entity target, Holder<SoundEvent> sound,
                SoundSource category, float volume, float pitch, long seed) { throw unsupported(); }
        @Override public void gameEvent(Holder<GameEvent> event, Vec3 position, GameEvent.Context context) { throw unsupported(); }
        @Override public void levelEvent(Entity player, int event, BlockPos pos, int data) { throw unsupported(); }
        @Override public void explode(Entity source, DamageSource damage, ExplosionDamageCalculator calculator,
                double x, double y, double z, float power, boolean fire, ExplosionInteraction interaction,
                ParticleOptions small, ParticleOptions large, WeightedList<ExplosionParticleInfo> particles,
                Holder<SoundEvent> sound) { throw unsupported(); }

        private static UnsupportedOperationException unsupported() {
            return new UnsupportedOperationException("operation outside the placement and mining fixtures");
        }
    }
}
