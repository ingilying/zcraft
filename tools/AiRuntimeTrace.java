import com.google.common.collect.ImmutableList;
import com.mojang.datafixers.util.Pair;
import java.lang.reflect.Proxy;
import java.nio.file.Files;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.FluidTags;
import net.minecraft.util.RandomSource;
import net.minecraft.world.entity.*;
import net.minecraft.world.entity.ai.Brain;
import net.minecraft.world.entity.ai.control.JumpControl;
import net.minecraft.world.entity.ai.control.LookControl;
import net.minecraft.world.entity.ai.goal.AvoidEntityGoal;
import net.minecraft.world.entity.ai.goal.BreakDoorGoal;
import net.minecraft.world.entity.ai.goal.FleeSunGoal;
import net.minecraft.world.entity.ai.goal.MoveThroughVillageGoal;
import net.minecraft.world.entity.ai.goal.RemoveBlockGoal;
import net.minecraft.world.entity.ai.goal.target.HurtByTargetGoal;
import net.minecraft.world.entity.ai.goal.target.NearestAttackableTargetGoal;
import net.minecraft.world.entity.ai.targeting.TargetingConditions;
import net.minecraft.world.entity.ai.goal.FloatGoal;
import net.minecraft.world.entity.ai.goal.GoalSelector;
import net.minecraft.world.entity.ai.goal.LeapAtTargetGoal;
import net.minecraft.world.entity.ai.goal.MeleeAttackGoal;
import net.minecraft.world.entity.ai.goal.RangedBowAttackGoal;
import net.minecraft.world.entity.ai.goal.RestrictSunGoal;
import net.minecraft.world.entity.ai.goal.ZombieAttackGoal;
import net.minecraft.world.entity.monster.skeleton.AbstractSkeleton;
import net.minecraft.world.entity.monster.spider.Spider;
import net.minecraft.world.entity.ai.goal.BreedGoal;
import net.minecraft.world.entity.ai.goal.TemptGoal;
import net.minecraft.world.entity.ai.goal.SpearUseGoal;
import net.minecraft.world.entity.ai.goal.SwellGoal;
import net.minecraft.world.entity.ai.goal.EatBlockGoal;
import net.minecraft.world.entity.ai.goal.PanicGoal;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.entity.ai.sensing.Sensing;
import net.minecraft.world.entity.monster.Creeper;
import net.minecraft.world.entity.ai.util.RandomPos;
import net.minecraft.world.entity.ai.goal.LookAtPlayerGoal;
import net.minecraft.world.entity.ai.goal.RandomLookAroundGoal;
import net.minecraft.world.entity.ai.goal.WaterAvoidingRandomStrollGoal;
import net.minecraft.world.entity.ai.goal.FollowParentGoal;
import net.minecraft.world.entity.ai.navigation.GroundPathNavigation;
import net.minecraft.world.entity.ai.navigation.PathNavigation;
import net.minecraft.world.entity.animal.cow.Cow;
import net.minecraft.tags.TagKey;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.entity.ai.memory.*;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.entity.schedule.Activity;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.material.Fluids;
import net.minecraft.world.level.pathfinder.*;
import net.minecraft.world.level.storage.WritableLevelData;
import net.minecraft.world.phys.*;

// Standalone JAR probe. No world, chunk generator or server thread is started.
public class AiRuntimeTrace {
    // Only the fixture objects need to bypass constructors requiring a live server.
    static <T> T fixture(Class<T> type) throws Exception {
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        return type.cast(((sun.misc.Unsafe) field.get(null)).allocateInstance(type));
    }

    static void set(Class<?> owner, Object object, String name, Object value) throws Exception {
        var field = owner.getDeclaredField(name);
        field.setAccessible(true);
        field.set(object, value);
    }

    static class TestBrain extends Brain<LivingEntity> {
        TestBrain() {
            super(List.of(MemoryModuleType.IS_PANICKING, MemoryModuleType.LAST_SLEPT),
                List.of(), List.of(), MemoryMap.EMPTY, RandomSource.create(1));
            addActivity(Activity.IDLE, ImmutableList.of(), Set.of(), Set.of());
            addActivity(Activity.PANIC, ImmutableList.of(),
                Set.of(Pair.of(MemoryModuleType.IS_PANICKING, MemoryStatus.VALUE_PRESENT)),
                Set.of(MemoryModuleType.LAST_SLEPT));
        }
    }

    static String brain() throws Exception {
        var level = fixture(ServerLevel.class);
        long[] time = {0};
        var data = Proxy.newProxyInstance(AiRuntimeTrace.class.getClassLoader(),
            new Class[]{WritableLevelData.class}, (obj, method, args) -> {
                if (method.getName().equals("getGameTime")) return time[0];
                throw new AssertionError(method);
            });
        set(Level.class, level, "levelData", data);
        var brain = new TestBrain();
        brain.setMemoryWithExpiry(MemoryModuleType.IS_PANICKING, true, 2);
        brain.setMemory(MemoryModuleType.LAST_SLEPT, 41L);
        var lines = new StringBuilder();
        for (; time[0] < 4; time[0]++) {
            brain.tick(level, null);
            brain.setActiveActivityToFirstValid(List.of(Activity.PANIC, Activity.IDLE));
            lines.append(time[0]).append(" ").append(brain.isActive(Activity.PANIC)).append(" ")
                .append(brain.getTimeUntilExpiry(MemoryModuleType.IS_PANICKING)).append(" ")
                .append(brain.hasMemoryValue(MemoryModuleType.LAST_SLEPT)).append("\n");
        }
        return lines.toString();
    }

    static class Body extends Zombie {
        Body() { super(null); }
        boolean wet;
        boolean lava;
        double depth;
        boolean jumped;
        JumpControl jumps;
        LookControl looks;
        boolean alive;
        public boolean isAlive() { return alive; }
        public boolean isDeadOrDying() { return !alive; }
        public LookControl getLookControl() { return looks; }
        RandomSource rng;
        public LivingEntity getControllingPassenger() { return null; }
        public RandomSource getRandom() { return rng; }
        public JumpControl getJumpControl() { return jumps; }
        public void setJumping(boolean value) { jumped = value; }
        public boolean isInLava() { return lava; }
        public double getFluidHeight(TagKey<Fluid> tag) {
            return tag == FluidTags.ENTITY_FLOATABLE ? depth : 0;
        }
        EnumMap<PathType, Float> costs;
        public float maxUpStep() { return 0.6f; }
        public boolean isInWater() { return wet; }
        public float getPathfindingMalus(PathType type) { return costs.getOrDefault(type, type.getMalus()); }
        public void setPathfindingMalus(PathType type, float cost) { costs.put(type, cost); }
    }

    // Isolate the use gate from terrain. Each row consumes one shared Java random stream.
    static String escape() {
        var lines = new StringBuilder();
        for (int seed : new int[]{0, 1, 42, 1000}) {
            var rng = RandomSource.create(seed);
            for (int i = 0; i < 18; i++) {
                int x = i % 5 - 2, z = i % 7 - 3;
                int min = i % 3 == 0 ? 0 : i % 3 == 1 ? 4 : 7;
                int max = min == 0 ? 16 : min == 4 ? 5 : 9;
                var pos = RandomPos.generateRandomDirectionWithinRadians(
                    rng, min, max, 7, 0, x, z, (float) (Math.PI / 2));
                lines.append(seed + " " + x + " " + z + " " + min + " " + max + " ")
                    .append(pos == null ? "-" : pos.getX() + " " + pos.getY() + " " + pos.getZ())
                    .append("\n");
            }
        }
        return lines.toString();
    }

    static String spear() throws Exception {
        var lines = new StringBuilder();
        var flee = SpearUseGoal.SpearUseState.class.getDeclaredField("fleeingTime");
        flee.setAccessible(true);
        // Durations from Item.Properties.spear. Drive the actual Paper goal
        // counters independently of item registry and terrain initialization.
        for (int duration : new int[]{1, 2, 3, 183, 210, 237, 263, 289, 315}) {
            var state = new SpearUseGoal.SpearUseState();
            state.startEngagement((duration + 1) / 2);
            int passes = 1;
            while (!state.tickAndCheckEngagement() && passes < 1000) passes++;
            flee.setInt(state, 1);
            int fleeing = 1;
            while (!state.tickAndCheckFleeing() && fleeing < 1000) fleeing++;
            lines.append(duration + " " + passes + " " + fleeing + "\n");
        }
        return lines.toString();
    }

    static String idle() throws Exception {
        var body = fixture(Body.class);
        var stroll = new WaterAvoidingRandomStrollGoal(body, 1.0) {
            protected Vec3 getPosition() { return Vec3.ZERO; }
        };
        var turn = new RandomLookAroundGoal(body);
        var watch = new LookAtPlayerGoal(body, net.minecraft.world.entity.player.Player.class, 6);
        var watchTime = LookAtPlayerGoal.class.getDeclaredField("lookTime");
        var turnTime = RandomLookAroundGoal.class.getDeclaredField("lookTime");
        var relX = RandomLookAroundGoal.class.getDeclaredField("relX");
        for (var field : List.of(watchTime, turnTime, relX)) field.setAccessible(true);
        var lines = new StringBuilder();
        for (int seed : new int[]{0, 1, 42, 73, 101, 257, 1000, 65535}) {
            body.rng = RandomSource.create(seed);
            for (int i = 0; i < 256; i++) {
                boolean walk = stroll.canUse();
                boolean rotate = turn.canUse();
                if (rotate) turn.start();
                if (rotate || walk) {
                    watch.start();
                    lines.append(seed).append(" ").append(i).append(" ").append(walk)
                        .append(" ").append(rotate ? turnTime.getInt(turn) : -1)
                        .append(" ").append(rotate ? relX.getDouble(turn) : 0)
                        .append(" ").append(watchTime.getInt(watch)).append("\n");
                }
            }
        }
        return lines.toString();
    }

    static String looking() throws Exception {
        var mob = fixture(Body.class);
        var target = fixture(Body.class);
        set(Entity.class, mob, "position", new Vec3(1, 2, 3));
        set(Entity.class, mob, "eyeHeight", 1.25f);
        set(Entity.class, target, "eyeHeight", 1.5f);
        var lines = new StringBuilder();
        for (int seed : new int[]{1, 42, 73, 1000}) {
            for (int range : new int[]{0, 6, 8}) {
                mob.rng = RandomSource.create(seed);
                mob.looks = new LookControl(mob);
                target.alive = true;
                set(Entity.class, target, "position", new Vec3(1 + range, 2, 3));
                var watch = new LookAtPlayerGoal(mob, net.minecraft.world.entity.player.Player.class, range);
                var turn = new RandomLookAroundGoal(mob);
                var goal = range == 0 ? turn : watch;
                set(LookAtPlayerGoal.class, watch, "lookAt", target);
                goal.start();
                int updates = 0;
                while (goal.canContinueToUse() && updates < 100) {
                    goal.tick();
                    updates++;
                }
                var control = mob.getLookControl();
                lines.append(seed + " " + range + " " + goal.requiresUpdateEveryTick() + " " + updates
                    + " " + control.getWantedX() + " " + control.getWantedY() + " " + control.getWantedZ());
                if (range > 0) {
                    watch.start();
                    for (double extra : new double[]{0, 0.001, -0.001}) {
                        set(Entity.class, target, "position", new Vec3(1 + range + extra, 2, 3));
                        lines.append(" " + watch.canContinueToUse());
                    }
                    target.alive = false;
                    lines.append(" " + watch.canContinueToUse());
                }
                lines.append("\n");
            }
        }
        return lines.toString();
    }

    static String floating() throws Exception {
        var body = fixture(Body.class);
        body.jumps = new JumpControl(body);
        body.rng = RandomSource.create(73);
        // Skip the constructor's live server configuration and navigation setup.
        var goal = fixture(FloatGoal.class);
        set(FloatGoal.class, goal, "mob", body);
        set(FloatGoal.class, goal, "fluid", FluidTags.ENTITY_FLOATABLE);
        var lines = new StringBuilder();
        for (float eye : new float[]{1.3f, 0.3f}) {
            set(Entity.class, body, "eyeHeight", eye);
            for (double depth : new double[]{0, 0.2, 0.4, 0.41, 1.0, -1}) {
                body.lava = depth < 0;
                body.depth = Math.max(0, depth);
                lines.append(eye).append(" ").append(depth).append(" ");
                if (goal.canUse()) {
                    for (int i = 0; i < 16; i++) {
                        goal.tick();
                        body.jumps.tick();
                        lines.append(body.jumped ? '1' : '0');
                    }
                } else lines.append("-");
                lines.append("\n");
            }
        }
        return lines.toString();
    }

    static class ParentNavigation extends GroundPathNavigation {
        ParentNavigation() { super(null, null); }
        boolean requested;
        double expectedSpeed;
        public void stop() { requested = false; }
        public boolean moveTo(Entity target, int range, double speed) {
            if (range != 1 || speed != expectedSpeed) throw new AssertionError();
            requested = true;
            return true;
        }
    }

    static class TestCow extends Cow {
        TestCow() { super(null, null); }
        int age;
        boolean alive;
        ParentNavigation navigation;
        LookControl looks;
        boolean love, panic;
        public LookControl getLookControl() { return looks; }
        public boolean isInLove() { return love; }
        public boolean isPanicking() { return panic; }
        public int getAge() { return age; }
        public boolean isAlive() { return alive; }
        public GroundPathNavigation getNavigation() { return navigation; }
    }

    static class TestBreed extends BreedGoal {
        TestBreed(TestCow cow) { super(cow, 1.0); }
        boolean born;
        protected void breed() { born = true; }
    }

    // No world is loaded. Report grass for acquisition, then air to exercise
    // EatBlockGoal's second block check without invoking Bukkit events.
    static class Pasture extends ServerLevel {
        Pasture() {
            super(null, null, null, null, null, null, false, 0L, null, false,
                null, null, null, null, null, null);
        }
        boolean grass;
        int event;
        int reads;
        public void broadcastEntityEvent(Entity mob, byte value) { event = value; }
        public net.minecraft.world.level.block.state.BlockState getBlockState(BlockPos pos) {
            reads++;
            return (grass && pos.getY() < 0 ? Blocks.GRASS_BLOCK : Blocks.AIR).defaultBlockState();
        }
    }

    static class Grazer extends TestCow {
        RandomSource random;
        public RandomSource getRandom() { return random; }
        public BlockPos blockPosition() { return BlockPos.ZERO; }
    }

    static class Pond extends Pasture {
        Set<BlockPos> water;
        long now;
        public long getGameTime() { return now; }
        public net.minecraft.world.level.block.state.BlockState getBlockState(BlockPos pos) {
            if (water.contains(pos)) return Blocks.WATER.defaultBlockState();
            return super.getBlockState(pos);
        }
    }

    static class FleeNavigation extends ParentNavigation {
        double speed;
        BlockPos destination;
        public boolean isDone() { return !requested; }
        public boolean moveTo(double x, double y, double z, double modifier) {
            destination = BlockPos.containing(x, y, z);
            speed = modifier;
            requested = true;
            return true;
        }
    }

    static class BurningCow extends Grazer {
        public boolean isOnFire() { return true; }
    }

    static class WaterPanic extends PanicGoal {
        WaterPanic(TestCow mob, double speed) { super(mob, speed); }
        protected boolean shouldPanic() { return mob.getLastDamageSource() != null; }
        protected boolean findRandomPosition() { return false; }
        // Use Paper's ordered iterator without the live chunk section cache.
        protected BlockPos lookForWater(net.minecraft.world.level.LevelReader level, Entity mob, int range) {
            for (var pos : BlockPos.withinBoxByManhattanDistance(mob.blockPosition(), range, 1, range)) {
                if (level.getBlockState(pos).getFluidState().is(FluidTags.WATER)) return pos.immutable();
            }
            return null;
        }
    }

    static String panic() throws Exception {
        var pond = fixture(Pond.class);
        var cow = fixture(BurningCow.class);
        var nav = fixture(FleeNavigation.class);
        cow.navigation = nav;
        set(Entity.class, cow, "level", pond);
        set(LivingEntity.class, cow, "lastDamageSource", fixture(DamageSource.class));
        var lines = new StringBuilder();
        for (double speed : new double[]{1.25, 1.4, 2.0}) {
            for (var water : List.of(
                Set.of(new BlockPos(3, 0, 0), new BlockPos(2, 0, 2)),
                Set.of(new BlockPos(0, 0, -3), new BlockPos(0, 0, 3)),
                Set.of(new BlockPos(2, 0, 0), new BlockPos(-2, 0, 0)),
                Set.of(new BlockPos(1, 2, 0), new BlockPos(-5, -1, 5)),
                Set.of(new BlockPos(6, 0, 0)))) {
                pond.water = water;
                var goal = new WaterPanic(cow, speed);
                pond.now = 40;
                lines.append(speed + " " + goal.canUse());
                if (goal.canUse()) {
                    goal.start();
                    var pos = nav.destination;
                    pond.now = 41;
                    lines.append(" " + pos.getX() + " " + pos.getY() + " " + pos.getZ()
                        + " " + nav.speed + " " + goal.canUse() + " " + goal.canContinueToUse());
                    nav.requested = false;
                    lines.append(" " + goal.canContinueToUse());
                    goal.stop();
                }
                lines.append("\n");
            }
        }
        return lines.toString();
    }

    static class Meadow extends Pasture {
        boolean empty;
        public int getMinY() { return -64; }
        public int getHeight() { return 384; }
        public int getMaxY() { return 319; }
        public boolean isOutsideBuildHeight(int y) { return y < getMinY() || y > getMaxY(); }
        public PathTypeCache getPathTypeCache() { return FLAT; }
        static final PathTypeCache FLAT = new PathTypeCache() {
            public PathType getOrCompute(net.minecraft.world.level.BlockGetter level, BlockPos pos) {
                return level.getBlockState(pos).isAir() ? PathType.OPEN : PathType.BLOCKED;
            }
        };
        public net.minecraft.world.level.material.FluidState getFluidState(BlockPos pos) {
            return getBlockState(pos).getFluidState();
        }
        public net.minecraft.world.level.block.state.BlockState getBlockState(BlockPos pos) {
            return (!empty && pos.getY() < 0 ? Blocks.DIRT : Blocks.AIR).defaultBlockState();
        }
    }

    static class Walker extends Grazer {
        boolean wet;
        public boolean isInWater() { return wet; }
        public boolean hasHome() { return false; }
        public float getWalkTargetValue(BlockPos pos) { return 0; }
        public float getPathfindingMalus(PathType type) { return type.getMalus(); }
    }

    static class Stroll extends WaterAvoidingRandomStrollGoal {
        Stroll(Walker mob) { super(mob, 1.0); }
        public Vec3 sample() { return getPosition(); }
    }

    static String strolling() throws Exception {
        var level = fixture(Meadow.class);
        var mob = fixture(Walker.class);
        mob.navigation = fixture(ParentNavigation.class);
        set(PathNavigation.class, mob.navigation, "level", level);
        set(Entity.class, mob, "level", level);
        set(Entity.class, mob, "position", new Vec3(0.5, 0, 0.5));
        var goal = new Stroll(mob);
        var lines = new StringBuilder();
        for (int seed : new int[]{1, 2, 3, 4, 42, 73, 586, 1000, 5184}) {
            for (int mode = 0; mode < 3; mode++) {
                level.empty = mode == 2;
                mob.wet = mode != 0;
                mob.random = RandomSource.create(seed);
                var pos = goal.sample();
                lines.append(seed + " " + mode + " " + mob.random.nextInt(1000000));
                if (pos != null) lines.append(" " + pos.x + " " + pos.y + " " + pos.z);
                lines.append("\n");
            }
        }
        return lines.toString();
    }

    static class AvoidNavigation extends ParentNavigation {
        boolean allowPath = true;
        boolean done = false;
        double speed;
        public Path createPath(BlockPos pos, int reach) {
            return allowPath ? new Path(List.of(new Node(pos.getX(), pos.getY(), pos.getZ())), pos, true) : null;
        }
        public boolean moveTo(Path path, double speed) {
            this.speed = speed;
            this.done = false;
            return path != null;
        }
        public void setSpeedModifier(double speed) { this.speed = speed; }
        public boolean isDone() { return done; }
    }

    static class AvoidMeadow extends Meadow {
        List<Mob> threats = List.of();
        public <T extends Entity> List<T> getEntitiesOfClass(Class<T> type, AABB box, java.util.function.Predicate<? super T> pred) {
            var out = new ArrayList<T>();
            for (var entity : threats) {
                if (type.isInstance(entity) && box.intersects(entity.getBoundingBox()) && pred.test(type.cast(entity))) {
                    out.add(type.cast(entity));
                }
            }
            return out;
        }
    }

    static class Avoider extends Walker {
        Sensing sight;
        public Sensing getSensing() { return sight; }
        public boolean canAttack(LivingEntity target) { return target.isAlive(); }
        protected boolean considersEntityAsAlly(Entity entity) { return false; }
    }

    static class Threat extends Mob {
        Threat() { super(null, null); }
        boolean alive = true;
        public boolean isAlive() { return alive; }
        public boolean canBeSeenByAnyone() { return alive; }
        public double getVisibilityPercent(ServerLevel level, Entity targeter) { return 1.0; }
        protected boolean considersEntityAsAlly(Entity entity) { return false; }
    }

    static String avoidance() throws Exception {
        var level = fixture(AvoidMeadow.class);
        var mob = fixture(Avoider.class);
        var nav = fixture(AvoidNavigation.class);
        mob.navigation = nav;
        mob.sight = new Sensing(mob) {
            public boolean hasLineOfSight(Entity target) { return true; }
        };
        set(PathNavigation.class, nav, "level", level);
        set(Entity.class, mob, "level", level);
        set(Entity.class, mob, "position", new Vec3(0.5, 0, 0.5));
        set(Entity.class, mob, "bb", EntityDimensions.scalable(0.6f, 1.7f).makeBoundingBox(new Vec3(0.5, 0, 0.5)));
        var threat = fixture(Threat.class);
        threat.alive = true;
        set(Entity.class, threat, "level", level);
        level.threats = List.of(threat);
        var lines = new StringBuilder();
        for (double[] pos : new double[][]{
            {4.5, 0, 0.5},
            {0.5, 4.71, 0.5},
            {0.5, 4.69, 0.5},
            {6.51, 0, 0.5},
            {6.5, 0, 0.5},
        }) {
            var tp = new Vec3(pos[0], pos[1], pos[2]);
            set(Entity.class, threat, "position", tp);
            set(Entity.class, threat, "bb", EntityDimensions.scalable(0.6f, 0.7f).makeBoundingBox(tp));
            // Seed 3 hits y=0 on the flat meadow in DefaultRandomPos.getPosAway.
            int hitSeed = -1;
            var goal = new AvoidEntityGoal<>(mob, Mob.class, 6.0f, 1.0, 1.2);
            for (int s : new int[]{1, 2, 3, 4, 5, 6, 7, 8, 9, 10}) {
                mob.random = RandomSource.create(s);
                nav.allowPath = true;
                if (goal.canUse()) { hitSeed = s; break; }
            }
            boolean use = hitSeed >= 0;
            lines.append(pos[0] + " " + pos[1] + " " + hitSeed + " " + use);
            if (use) {
                goal.start();
                lines.append(" " + nav.speed);
                for (double dist : new double[]{6.99, 7.0, 7.01}) {
                    set(Entity.class, threat, "position", new Vec3(0.5 + dist, 0, 0.5));
                    goal.tick();
                    lines.append(" " + nav.speed);
                }
                nav.done = false;
                lines.append(" " + goal.canContinueToUse());
                nav.done = true;
                lines.append(" " + goal.canContinueToUse());
                goal.stop();
                mob.random = RandomSource.create(hitSeed);
                set(Entity.class, threat, "position", tp);
                nav.allowPath = false;
                lines.append(" " + goal.canUse());
            }
            lines.append("\n");
        }
        return lines.toString();
    }

    static class SunNavigation extends FleeNavigation {
        boolean avoidSun;
        boolean ground = true;
        public boolean canNavigateGround() { return ground; }
        public void setAvoidSun(boolean avoidSun) { this.avoidSun = avoidSun; }
    }

    static class SunLevel extends Meadow {
        boolean bright;
        int shadeSky;
        Set<BlockPos> shaded = Set.of();
        public boolean isBrightOutside() { return bright; }
        public boolean canSeeSky(BlockPos pos) { return !shaded.contains(pos); }
        public int getMaxLocalRawBrightness(BlockPos pos) { return shaded.contains(pos) ? shadeSky : 15; }
        public float getLightLevelDependentMagicValue(BlockPos pos) {
            float v = getMaxLocalRawBrightness(pos) / 15.0f;
            return v / (4.0f - 3.0f * v);
        }
    }

    static class SunWalker extends Avoider {
        net.minecraft.world.item.ItemStack head = net.minecraft.world.item.ItemStack.EMPTY;
        boolean burning;
        LivingEntity foe;
        public net.minecraft.world.item.ItemStack getItemBySlot(EquipmentSlot slot) {
            return slot == EquipmentSlot.HEAD ? head : net.minecraft.world.item.ItemStack.EMPTY;
        }
        public boolean isOnFire() { return burning; }
        public LivingEntity getTarget() { return foe; }
        public float getWalkTargetValue(BlockPos pos) { return -level().getPathfindingCostFromLightLevels(pos); }
    }

    static String sunlight() throws Exception {
        var level = fixture(SunLevel.class);
        var mob = fixture(SunWalker.class);
        var nav = fixture(SunNavigation.class);
        var helmetStack = fixture(net.minecraft.world.item.ItemStack.class);
        set(net.minecraft.world.item.ItemStack.class, helmetStack, "item", Holder.direct(net.minecraft.world.item.Items.IRON_HELMET));
        set(net.minecraft.world.item.ItemStack.class, helmetStack, "count", 1);
        mob.navigation = nav;
        set(PathNavigation.class, nav, "level", level);
        set(Entity.class, mob, "level", level);
        set(Entity.class, mob, "position", new Vec3(0.5, 0, 0.5));
        var restrict = new RestrictSunGoal(mob);
        var lines = new StringBuilder();
        for (boolean bright : new boolean[]{true, false}) {
            for (boolean helmet : new boolean[]{false, true}) {
                for (boolean ground : new boolean[]{true, false}) {
                    level.bright = bright;
                    mob.head = helmet ? helmetStack : net.minecraft.world.item.ItemStack.EMPTY;
                    nav.ground = ground;
                    nav.avoidSun = false;
                    boolean use = restrict.canUse();
                    if (use) restrict.start();
                    boolean afterStart = nav.avoidSun;
                    if (use) restrict.stop();
                    lines.append("restrict " + bright + " " + helmet + " " + ground
                        + " " + use + " " + afterStart + " " + nav.avoidSun + "\n");
                }
            }
        }
        var flee = new FleeSunGoal(mob, 1.0);
        level.bright = true;
        mob.head = net.minecraft.world.item.ItemStack.EMPTY;
        mob.burning = true;
        mob.foe = null;
        nav.ground = true;
        var shade = new HashSet<BlockPos>();
        for (int x = 3; x <= 10; x++) {
            for (int y = -3; y <= 2; y++) {
                for (int z = -10; z <= 10; z++) {
                    shade.add(new BlockPos(x, y, z));
                }
            }
        }
        level.shaded = shade;
        for (int sky : new int[]{11, 12, 13, 14}) {
            level.shadeSky = sky;
            mob.random = RandomSource.create(42);
            nav.requested = false;
            boolean use = flee.canUse();
            lines.append("flee " + sky + " " + use);
            if (use) {
                flee.start();
                lines.append(" " + nav.destination.getX() + " " + nav.destination.getY()
                    + " " + nav.destination.getZ() + " " + nav.speed + " " + flee.canContinueToUse());
                nav.requested = false;
                lines.append(" " + flee.canContinueToUse());
            }
            lines.append("\n");
        }
        return lines.toString();
    }

    static class MeleeLevel extends Meadow {
        long gameTime;
        public long getGameTime() { return gameTime; }
    }

    static class MeleeNavigation extends AvoidNavigation {
        boolean moveOk = true;
        int moveCalls;
        public boolean moveTo(Entity target, int accuracy, double speed) {
            moveCalls++;
            this.speed = speed;
            this.done = !moveOk;
            return moveOk;
        }
        public Path createPath(Entity target, int accuracy) {
            return createPath(target.blockPosition(), accuracy);
        }
    }

    static class MeleeZombie extends Zombie {
        MeleeZombie() { super(null); }
        MeleeNavigation nav;
        LookControl looks;
        Sensing sight;
        RandomSource rng;
        LivingEntity foe;
        boolean aggro;
        int swings;
        int hits;
        public GroundPathNavigation getNavigation() { return nav; }
        public LookControl getLookControl() { return looks; }
        public Sensing getSensing() { return sight; }
        public RandomSource getRandom() { return rng; }
        public LivingEntity getTarget() { return foe; }
        public void setAggressive(boolean value) { aggro = value; }
        public net.minecraft.world.item.ItemStack getActiveItem() { return net.minecraft.world.item.ItemStack.EMPTY; }
        public void swingForAttack(net.minecraft.world.InteractionHand hand) { swings++; }
        public boolean doHurtTarget(ServerLevel level, Entity target) { hits++; return true; }
    }

    static String melee() throws Exception {
        var level = fixture(MeleeLevel.class);
        var zombie = fixture(MeleeZombie.class);
        var target = fixture(Threat.class);
        target.alive = true;
        var nav = fixture(MeleeNavigation.class);
        nav.allowPath = true;
        nav.moveOk = true;
        zombie.nav = nav;
        zombie.looks = new LookControl(zombie);
        zombie.sight = new Sensing(zombie) {
            public boolean hasLineOfSight(Entity e) { return true; }
        };
        set(PathNavigation.class, nav, "level", level);
        set(Entity.class, zombie, "level", level);
        set(Entity.class, target, "level", level);
        var origin = new Vec3(0.5, 0, 0.5);
        set(Entity.class, zombie, "position", origin);
        set(Entity.class, zombie, "bb", EntityDimensions.scalable(0.6f, 1.95f).makeBoundingBox(origin));
        var lines = new StringBuilder();
        // 1. Mob.isWithinMeleeAttackRange boundary checks (0.6 player & 1.4 iron golem & vertical).
        for (double[] c : new double[][]{
            {1.42, 0, 0.6, 1.8},
            {1.428, 0, 0.6, 1.8},
            {1.429, 0, 0.6, 1.8},
            {1.828, 0, 1.4, 2.7},
            {1.829, 0, 1.4, 2.7},
            {0.5, 1.94, 0.6, 1.8},
            {0.5, 1.96, 0.6, 1.8},
        }) {
            var tp = new Vec3(0.5 + c[0], c[1], 0.5);
            set(Entity.class, target, "position", tp);
            set(Entity.class, target, "bb", EntityDimensions.scalable((float) c[2], (float) c[3]).makeBoundingBox(tp));
            lines.append("reach " + c[0] + " " + c[1] + " " + c[2] + " " + zombie.isWithinMeleeAttackRange(target) + "\n");
        }
        // 2. MeleeAttackGoal 20-tick canUse cooldown & repath delay tiers.
        var tpClose = new Vec3(1.5, 0, 0.5);
        set(Entity.class, target, "position", tpClose);
        set(Entity.class, target, "blockPosition", BlockPos.containing(tpClose));
        set(Entity.class, target, "bb", EntityDimensions.scalable(0.6f, 1.8f).makeBoundingBox(tpClose));
        zombie.foe = target;
        var goal = new ZombieAttackGoal(zombie, 1.0, false);
        level.gameTime = 20;
        boolean u20 = goal.canUse();
        level.gameTime = 39;
        boolean u39 = goal.canUse();
        level.gameTime = 40;
        boolean u40 = goal.canUse();
        lines.append("cooldown " + u20 + " " + u39 + " " + u40 + "\n");
        // 3. ZombieAttackGoal raiseArmTicks & attack cooldown over 22 ticks.
        zombie.rng = RandomSource.create(42);
        zombie.swings = 0;
        zombie.hits = 0;
        goal.start();
        for (int t = 1; t <= 22; t++) {
            goal.tick();
            lines.append("tick " + t + " " + zombie.aggro + " " + zombie.swings + " " + zombie.hits + "\n");
        }
        goal.stop();
        lines.append("stop " + zombie.aggro + "\n");
        // 4. Repath delay calculation across distance tiers & failed path.
        var repathField = MeleeAttackGoal.class.getDeclaredField("ticksUntilNextPathRecalculation");
        repathField.setAccessible(true);
        for (double[] tier : new double[][]{{10, 1}, {17, 1}, {33, 1}, {10, 0}}) {
            var g = new MeleeAttackGoal(zombie, 1.2, false);
            var tp = new Vec3(0.5 + tier[0], 0, 0.5);
            set(Entity.class, target, "position", tp);
            set(Entity.class, target, "bb", EntityDimensions.scalable(0.6f, 1.8f).makeBoundingBox(tp));
            zombie.rng = RandomSource.create(73);
            nav.moveOk = tier[1] > 0;
            g.start();
            g.tick();
            lines.append("repath " + (int) tier[0] + " " + nav.moveOk + " " + repathField.getInt(g) + " " + nav.speed + "\n");
        }
        return lines.toString();
    }

    static class BowMoveControl extends net.minecraft.world.entity.ai.control.MoveControl {
        BowMoveControl() { super(null); }
        float fwd, side;
        public void strafe(float forward, float strafe) { this.fwd = forward; this.side = strafe; }
    }

    static class BowSkeleton extends AbstractSkeleton {
        BowSkeleton() { super(null, null); }
        MeleeNavigation nav;
        LookControl looks;
        BowMoveControl moves;
        Sensing sight;
        RandomSource rng;
        LivingEntity foe;
        boolean hasBow;
        boolean aggro;
        boolean using;
        int pullTicks;
        int shots;
        float lastPower;
        public GroundPathNavigation getNavigation() { return nav; }
        public LookControl getLookControl() { return looks; }
        public net.minecraft.world.entity.ai.control.MoveControl getMoveControl() { return moves; }
        public Sensing getSensing() { return sight; }
        public RandomSource getRandom() { return rng; }
        public LivingEntity getTarget() { return foe; }
        public void setAggressive(boolean value) { aggro = value; }
        public boolean isHolding(net.minecraft.world.item.Item item) { return hasBow && item == net.minecraft.world.item.Items.BOW; }
        public net.minecraft.world.item.ItemStack getMainHandItem() { return net.minecraft.world.item.ItemStack.EMPTY; }
        public net.minecraft.world.item.ItemStack getOffhandItem() { return net.minecraft.world.item.ItemStack.EMPTY; }
        public boolean isUsingItem() { return using; }
        public int getTicksUsingItem() { return pullTicks; }
        public void startUsingItem(net.minecraft.world.InteractionHand hand) { using = true; pullTicks = 0; }
        public void stopUsingItem() { using = false; pullTicks = 0; }
        public void performRangedAttack(LivingEntity target, float power) { shots++; lastPower = power; }
        public void lookAt(Entity entity, float maxY, float maxX) {}
        protected net.minecraft.sounds.SoundEvent getStepSound() { return null; }
    }

    static String bow() throws Exception {
        var skel = fixture(BowSkeleton.class);
        var target = fixture(Threat.class);
        var nav = fixture(MeleeNavigation.class);
        var moves = fixture(BowMoveControl.class);
        boolean[] los = {true};
        skel.nav = nav;
        skel.looks = new LookControl(skel);
        skel.moves = moves;
        skel.sight = new Sensing(skel) {
            public boolean hasLineOfSight(Entity e) { return los[0]; }
        };
        skel.hasBow = true;
        skel.foe = target;
        target.alive = true;
        set(Entity.class, skel, "position", new Vec3(0.5, 0, 0.5));
        var lines = new StringBuilder();
        var seeField = RangedBowAttackGoal.class.getDeclaredField("seeTime");
        var strafeField = RangedBowAttackGoal.class.getDeclaredField("strafingTime");
        var attackField = RangedBowAttackGoal.class.getDeclaredField("attackTime");
        for (var f : List.of(seeField, strafeField, attackField)) f.setAccessible(true);
        // 1. Hard (20) vs Normal (40) fire cadence + strafe distance bands + LOS reset.
        for (int interval : new int[]{20, 40}) {
            var goal = new RangedBowAttackGoal<>(skel, 1.0, interval, 15.0f);
            skel.rng = RandomSource.create(42);
            skel.shots = 0;
            skel.using = false;
            skel.pullTicks = 0;
            los[0] = true;
            set(Entity.class, target, "position", new Vec3(10.5, 0, 0.5));
            goal.start();
            for (int t = 0; t < 65; t++) {
                if (skel.using) skel.pullTicks++;
                moves.fwd = 0; moves.side = 0;
                goal.tick();
                if (t == 0 || t == 19 || t == 20 || t == 39 || t == 40 || t == 59 || t == 60) {
                    lines.append("cadence " + interval + " " + t + " " + skel.using + " " + skel.pullTicks
                        + " " + skel.shots + " " + attackField.getInt(goal)
                        + " " + seeField.getInt(goal) + " " + strafeField.getInt(goal)
                        + " " + moves.fwd + " " + moves.side + "\n");
                }
            }
            goal.stop();
        }
        // 2. LOS loss while drawing: kept at seeTime==-60, dropped at seeTime==-61, immediate reset on regain.
        var goal = new RangedBowAttackGoal<>(skel, 1.0, 20, 15.0f);
        skel.rng = RandomSource.create(73);
        skel.shots = 0; skel.using = false; skel.pullTicks = 0;
        set(Entity.class, target, "position", new Vec3(10.5, 0, 0.5));
        goal.start();
        los[0] = true;
        for (int t = 0; t < 10; t++) { if (skel.using) skel.pullTicks++; goal.tick(); }
        los[0] = false;
        for (int t = 1; t <= 62; t++) {
            if (skel.using) skel.pullTicks++;
            goal.tick();
            if (t == 1 || t == 60 || t == 61) {
                lines.append("los " + t + " " + seeField.getInt(goal) + " " + skel.using + " " + skel.shots + "\n");
            }
        }
        los[0] = true;
        if (skel.using) skel.pullTicks++;
        goal.tick();
        lines.append("regain " + seeField.getInt(goal) + " " + skel.using + "\n");
        // 3. Strafe distance bands (> 75% => forward 0.5, < 25% => backward -0.5).
        for (double dist : new double[]{5.0, 14.0, 16.0}) {
            set(Entity.class, target, "position", new Vec3(0.5 + dist, 0, 0.5));
            seeField.setInt(goal, 25);
            strafeField.setInt(goal, 0);
            moves.fwd = 0; moves.side = 0;
            goal.tick();
            lines.append("band " + dist + " " + strafeField.getInt(goal) + " " + moves.fwd + " " + moves.side + "\n");
        }
        return lines.toString();
    }

    static String spearKinetic() throws Exception {
        var zombie = fixture(MeleeZombie.class);
        var range = new net.minecraft.world.item.component.AttackRange(2.0f, 4.5f, 2.0f, 6.5f, 0.125f, 0.5f);
        var lines = new StringBuilder();
        lines.append("range " + range.effectiveMinRange(zombie) + " " + range.effectiveMaxRange(zombie)
            + " " + range.hitboxMargin() + "\n");
        // Iron spear conditions from Items.java: dismount(50, 11.0), knockback(135, 5.1), damage(225, 4.6)
        var dismount = net.minecraft.world.item.component.KineticWeapon.Condition.ofAttackerSpeed(50, 11.0f).get();
        var knockback = net.minecraft.world.item.component.KineticWeapon.Condition.ofAttackerSpeed(135, 5.1f).get();
        var damage = net.minecraft.world.item.component.KineticWeapon.Condition.ofRelativeSpeed(225, 4.6f).get();
        for (double[] c : new double[][]{
            {0, 0.91, 0.91},
            {0, 0.92, 0.92},
            {0, 1.02, 0.50},
            {0, 2.20, 0.50},
            {50, 2.20, 2.20},
            {51, 2.20, 2.20},
            {135, 1.02, 1.02},
            {136, 1.02, 1.02},
            {225, 0.92, 0.92},
            {226, 0.92, 0.92},
        }) {
            int t = (int) c[0];
            lines.append("cond " + t + " " + c[1] + " " + c[2] + " "
                + dismount.test(t, c[1], c[2], 0.2) + " "
                + knockback.test(t, c[1], c[2], 0.2) + " "
                + damage.test(t, c[1], c[2], 0.2) + "\n");
        }
        return lines.toString();
    }

    static class DoorLevel extends ServerLevel {
        DoorLevel() { super(null, null, null, null, null, null, false, 0L, null, false, null, null, null, null, null, null); }
        final Map<BlockPos, net.minecraft.world.level.block.state.BlockState> blocks = new HashMap<>();
        net.minecraft.world.Difficulty diff = net.minecraft.world.Difficulty.HARD;
        boolean mobGriefing = true;
        final List<String> events = new ArrayList<>();
        public net.minecraft.world.level.block.state.BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState());
        }
        public net.minecraft.world.Difficulty getDifficulty() { return diff; }
        public net.minecraft.world.level.gamerules.GameRules getGameRules() {
            var rules = new net.minecraft.world.level.gamerules.GameRules(
                net.minecraft.world.flag.FeatureFlags.VANILLA_SET);
            rules.set(net.minecraft.world.level.gamerules.GameRules.MOB_GRIEFING, mobGriefing, null);
            return rules;
        }
        public void levelEvent(int type, BlockPos pos, int data) {
            events.add("ev:" + type + ":" + pos.getX() + "," + pos.getY() + "," + pos.getZ());
        }
        public void destroyBlockProgress(int id, BlockPos pos, int progress) {
            events.add("prog:" + progress + ":" + pos.getX() + "," + pos.getY() + "," + pos.getZ());
        }
    }

    static class DoorNav extends GroundPathNavigation {
        DoorNav() { super(null, null); }
        Path currentPath;
        public Path getPath() { return currentPath; }
    }

    static class DoorZombie extends Zombie {
        DoorZombie() { super(null, null); }
        DoorNav nav;
        RandomSource rng;
        boolean swung;
        public GroundPathNavigation getNavigation() { return nav; }
        public RandomSource getRandom() { return rng; }
        public boolean isSwinging() { return false; }
        public void swingForAttack(net.minecraft.world.InteractionHand hand) { swung = true; }
        public net.minecraft.world.InteractionHand getUsedItemHand() {
            return net.minecraft.world.InteractionHand.MAIN_HAND;
        }
    }

    static String door() throws Exception {
        var level = fixture(DoorLevel.class);
        set(DoorLevel.class, level, "blocks", new HashMap<>());
        set(DoorLevel.class, level, "events", new ArrayList<>());
        level.diff = net.minecraft.world.Difficulty.HARD;
        level.mobGriefing = true;

        var zombie = fixture(DoorZombie.class);
        zombie.nav = fixture(DoorNav.class);
        zombie.rng = RandomSource.create(1234L);
        set(Entity.class, zombie, "level", level);
        set(Entity.class, zombie, "id", 77);
        set(Entity.class, zombie, "position", new Vec3(5.5, 64.0, 8.5));
        set(Entity.class, zombie, "blockPosition", new BlockPos(5, 64, 8));

        var closedOak = Blocks.OAK_DOOR.defaultBlockState()
            .setValue(net.minecraft.world.level.block.DoorBlock.OPEN, false);
        var openOak = Blocks.OAK_DOOR.defaultBlockState()
            .setValue(net.minecraft.world.level.block.DoorBlock.OPEN, true);
        var closedIron = Blocks.IRON_DOOR.defaultBlockState()
            .setValue(net.minecraft.world.level.block.DoorBlock.OPEN, false);
        var doorUpper = new BlockPos(6, 65, 8);
        var path = new Path(
            List.of(new Node(5, 64, 8), new Node(6, 64, 8), new Node(7, 64, 8)),
            new BlockPos(7, 64, 8),
            true
        );

        var goal = new BreakDoorGoal(zombie, d -> d == net.minecraft.world.Difficulty.HARD);
        var lines = new StringBuilder();

        // 1. canUse boundary checks
        level.blocks.put(doorUpper, closedOak);
        zombie.nav.currentPath = path;
        zombie.horizontalCollision = false;
        lines.append("use no_hcol " + goal.canUse() + "\n");
        zombie.horizontalCollision = true;
        zombie.nav.currentPath = null;
        lines.append("use no_path " + goal.canUse() + "\n");
        zombie.nav.currentPath = path;
        set(Entity.class, zombie, "position", new Vec3(4.49, 64.0, 8.0));
        set(Entity.class, zombie, "blockPosition", new BlockPos(4, 64, 8));
        lines.append("use dist_4.49 " + goal.canUse() + "\n");
        set(Entity.class, zombie, "position", new Vec3(4.50, 64.0, 8.0));
        lines.append("use dist_4.50 " + goal.canUse() + "\n");
        set(Entity.class, zombie, "position", new Vec3(5.5, 64.0, 8.5));
        set(Entity.class, zombie, "blockPosition", new BlockPos(5, 64, 8));
        level.mobGriefing = false;
        lines.append("use no_grief " + goal.canUse() + "\n");
        level.mobGriefing = true;
        level.diff = net.minecraft.world.Difficulty.NORMAL;
        lines.append("use normal " + goal.canUse() + "\n");
        level.diff = net.minecraft.world.Difficulty.HARD;
        level.blocks.put(doorUpper, openOak);
        lines.append("use open_oak " + goal.canUse() + "\n");
        level.blocks.put(doorUpper, closedIron);
        lines.append("use closed_iron " + goal.canUse() + "\n");
        level.blocks.remove(doorUpper);
        level.blocks.put(new BlockPos(5, 65, 8), closedOak);
        lines.append("use mob_above " + goal.canUse() + "\n");
        level.blocks.remove(new BlockPos(5, 65, 8));
        level.blocks.put(doorUpper, closedOak);
        lines.append("use ready " + goal.canUse() + "\n");

        // 2. Progress cadence ticks 1..239 + tick 240 progress=10 (diff=NORMAL skips Bukkit event)
        goal.start();
        level.events.clear();
        var progTicks = new StringBuilder();
        int knocks = 0;
        for (int t = 1; t <= 240; t++) {
            if (t == 240) level.diff = net.minecraft.world.Difficulty.NORMAL;
            level.events.clear();
            zombie.swung = false;
            goal.tick();
            for (String e : level.events) {
                if (e.startsWith("prog:")) {
                    if (progTicks.length() > 0) progTicks.append(",");
                    progTicks.append(t).append("=").append(e.substring(5, e.indexOf(':', 5)));
                } else if (e.startsWith("ev:1019:")) {
                    knocks++;
                    if (!zombie.swung) throw new AssertionError("expected swing on knock");
                }
            }
        }
        lines.append("progress " + progTicks + "\n");
        lines.append("knocks " + knocks + "\n");

        // 3. canContinueToUse boundaries (doorUpper center = (6.5, 65.5, 8.5), mob.y = 64.0)
        level.diff = net.minecraft.world.Difficulty.HARD;
        set(Entity.class, zombie, "position", new Vec3(6.5 - 1.32, 64.0, 8.5));
        lines.append("cont dist_1.32 " + goal.canContinueToUse() + "\n");
        set(Entity.class, zombie, "position", new Vec3(6.5 - 1.33, 64.0, 8.5));
        lines.append("cont dist_1.33 " + goal.canContinueToUse() + "\n");
        set(Entity.class, zombie, "position", new Vec3(5.5, 64.0, 8.5));
        level.diff = net.minecraft.world.Difficulty.NORMAL;
        lines.append("cont normal " + goal.canContinueToUse() + "\n");
        level.diff = net.minecraft.world.Difficulty.HARD;
        level.blocks.put(doorUpper, openOak);
        lines.append("cont open " + goal.canContinueToUse() + "\n");
        level.blocks.put(doorUpper, Blocks.AIR.defaultBlockState());
        lines.append("cont air " + goal.canContinueToUse() + "\n");
        // breakTime is 240 -> true; tick once to 241 -> false
        lines.append("cont t240 " + goal.canContinueToUse() + "\n");
        goal.tick();
        lines.append("cont t241 " + goal.canContinueToUse() + "\n");
        level.events.clear();
        goal.stop();
        lines.append("stop " + String.join(",", level.events) + "\n");
        return lines.toString();
    }

    static class EggChunk extends net.minecraft.world.level.chunk.LevelChunk {
        EggChunk() { super(null, null); }
        Map<BlockPos, net.minecraft.world.level.block.state.BlockState> blocks;
        public net.minecraft.world.level.block.state.BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState());
        }
    }

    static class EggChunkSource extends net.minecraft.server.level.ServerChunkCache {
        EggChunkSource() { super(null, null, null, null, null, null, 0, 0, false, null, null); }
        Set<String> loadedChunks;
        EggChunk chunk;
        public net.minecraft.world.level.chunk.LevelChunk getChunkAtIfLoadedImmediately(int cx, int cz) {
            return loadedChunks.contains(cx + "," + cz) ? chunk : null;
        }
    }

    static class EggLevel extends ServerLevel {
        EggLevel() { super(null, null, null, null, null, null, false, 0L, null, false, null, null, null, null, null, null); }
        Map<BlockPos, net.minecraft.world.level.block.state.BlockState> blocks;
        EggChunkSource source;
        boolean mobGriefing;
        public net.minecraft.server.level.ServerChunkCache getChunkSource() { return source; }
        public int getMinY() { return -64; }
        public int getHeight() { return 384; }
        public boolean isOutsideBuildHeight(int y) { return false; }
        public net.minecraft.world.level.block.state.BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState());
        }
        public net.minecraft.world.level.gamerules.GameRules getGameRules() {
            var rules = new net.minecraft.world.level.gamerules.GameRules(
                net.minecraft.world.flag.FeatureFlags.VANILLA_SET);
            rules.set(net.minecraft.world.level.gamerules.GameRules.MOB_GRIEFING, mobGriefing, null);
            return rules;
        }
        public <T extends net.minecraft.core.particles.ParticleOptions> int sendParticles(
            T particle, double x, double y, double z, int count, double dx, double dy, double dz, double speed
        ) { return 0; }
    }

    static class EggNav extends GroundPathNavigation {
        EggNav() { super(null, null); }
        int moves;
        double lastX, lastY, lastZ;
        public boolean moveTo(double x, double y, double z, double speed) {
            moves++;
            lastX = x; lastY = y; lastZ = z;
            return true;
        }
    }

    static class EggZombie extends Zombie {
        EggZombie() { super(null, null); }
        EggNav nav;
        RandomSource rng;
        public GroundPathNavigation getNavigation() { return nav; }
        public RandomSource getRandom() { return rng; }
        public boolean isWithinHome(BlockPos pos) { return true; }
    }

    static String turtleEgg() throws Exception {
        var level = fixture(EggLevel.class);
        level.blocks = new HashMap<>();
        level.source = fixture(EggChunkSource.class);
        level.source.loadedChunks = new HashSet<>();
        level.source.chunk = fixture(EggChunk.class);
        level.source.chunk.blocks = level.blocks;
        for (int cx = -2; cx <= 4; cx++) {
            for (int cz = -2; cz <= 4; cz++) {
                level.source.loadedChunks.add(cx + "," + cz);
            }
        }
        level.mobGriefing = true;

        var zombie = fixture(EggZombie.class);
        zombie.nav = fixture(EggNav.class);
        zombie.rng = RandomSource.create(77L);
        set(Entity.class, zombie, "level", level);
        set(Entity.class, zombie, "posLock", new Object());
        set(Entity.class, zombie, "position", new Vec3(10.5, 64.0, 10.5));
        set(Entity.class, zombie, "blockPosition", new BlockPos(10, 64, 10));
        set(Entity.class, zombie, "deltaMovement", Vec3.ZERO);

        var egg = Blocks.TURTLE_EGG.defaultBlockState();
        var stone = Blocks.STONE.defaultBlockState();
        List<Integer> progressTicks = new ArrayList<>();
        var goal = new RemoveBlockGoal(Blocks.TURTLE_EGG, zombie, 1.0, 3) {
            public double acceptedDistance() { return 1.14; }
            public void playDestroyProgressSound(LevelAccessor l, BlockPos p) {
                progressTicks.add(p.getX() * 10000 + p.getY() * 100 + p.getZ());
            }
        };
        var nextStartField = net.minecraft.world.entity.ai.goal.MoveToBlockGoal.class.getDeclaredField("nextStartTick");
        nextStartField.setAccessible(true);
        var blockPosField = net.minecraft.world.entity.ai.goal.MoveToBlockGoal.class.getDeclaredField("blockPos");
        blockPosField.setAccessible(true);
        var tryTicksField = net.minecraft.world.entity.ai.goal.MoveToBlockGoal.class.getDeclaredField("tryTicks");
        tryTicksField.setAccessible(true);
        var maxStayField = net.minecraft.world.entity.ai.goal.MoveToBlockGoal.class.getDeclaredField("maxStayTicks");
        maxStayField.setAccessible(true);

        var lines = new StringBuilder();
        // 1. Spiral priority: y=0 (dy=-1) at r=5 beats y=1 (dy=0) at r=0!
        level.blocks.put(new BlockPos(15, 63, 10), egg);
        level.blocks.put(new BlockPos(10, 64, 10), egg);
        boolean found = goal.canUse();
        var bp = (BlockPos) blockPosField.get(goal);
        lines.append("spiral_priority " + found + " " + bp.getX() + "," + bp.getY() + "," + bp.getZ()
            + " delay=" + nextStartField.getInt(goal) + "\n");

        // 2. Vertical and horizontal search bounds + clearance
        level.blocks.clear();
        for (int[] c : new int[][]{
            {10, 60, 10}, // dy=-4 (y=-3) -> true
            {10, 59, 10}, // dy=-5 -> false
            {10, 66, 10}, // dy=+2 (y=3) -> true
            {10, 67, 10}, // dy=+3 -> false
            {33, 64, 10}, // dx=23 -> true
            {34, 64, 10}, // dx=24 -> false
        }) {
            level.blocks.clear();
            level.blocks.put(new BlockPos(c[0], c[1], c[2]), egg);
            nextStartField.setInt(goal, 0);
            lines.append("bound " + c[0] + "," + c[1] + "," + c[2] + " " + goal.canUse() + "\n");
        }
        level.blocks.clear();
        level.blocks.put(new BlockPos(10, 64, 10), egg);
        level.blocks.put(new BlockPos(10, 66, 10), stone); // above(2) blocked
        nextStartField.setInt(goal, 0);
        lines.append("blocked_above2 " + goal.canUse() + "\n");

        // 3. Miss cooldown from RNG
        level.blocks.clear();
        zombie.rng = RandomSource.create(77L);
        nextStartField.setInt(goal, 0);
        boolean miss = goal.canUse();
        lines.append("miss " + miss + " delay=" + nextStartField.getInt(goal) + "\n");

        // 4. Approach repath cadence + tryTicks=1200/1201 + stomp vy/sound ticks 0..8
        level.blocks.put(new BlockPos(12, 64, 10), egg);
        zombie.rng = RandomSource.create(99L);
        nextStartField.setInt(goal, 0);
        if (!goal.canUse()) throw new AssertionError();
        zombie.nav.moves = 0;
        goal.start();
        lines.append("start moves=" + zombie.nav.moves + " maxStay=" + maxStayField.getInt(goal)
            + " target=" + zombie.nav.lastX + "," + zombie.nav.lastY + "," + zombie.nav.lastZ + "\n");
        var repathTicks = new StringBuilder();
        for (int t = 1; t <= 85; t++) {
            zombie.nav.moves = 0;
            goal.tick();
            if (zombie.nav.moves > 0) {
                if (repathTicks.length() > 0) repathTicks.append(",");
                repathTicks.append(t);
            }
        }
        lines.append("repath " + repathTicks + "\n");
        tryTicksField.setInt(goal, 1200);
        boolean c1200 = goal.canContinueToUse();
        tryTicksField.setInt(goal, 1201);
        boolean c1201 = goal.canContinueToUse();
        lines.append("giveup " + c1200 + " " + c1201 + "\n");

        // 5. Standing on top of egg at y=64.4375 -> closerToCenterThan((12,65,10), 1.14)
        set(Entity.class, zombie, "position", new Vec3(12.5, 64.4375, 10.5));
        set(Entity.class, zombie, "blockPosition", new BlockPos(12, 64, 10));
        goal.start();
        var stomp = new StringBuilder();
        for (int t = 0; t < 8; t++) {
            progressTicks.clear();
            set(Entity.class, zombie, "deltaMovement", Vec3.ZERO);
            goal.tick();
            if (t > 0) stomp.append(",");
            stomp.append(t).append(":").append(zombie.getDeltaMovement().y).append(":").append(progressTicks.size());
        }
        lines.append("stomp " + stomp + "\n");
        zombie.fallDistance = 0.0;
        goal.stop();
        lines.append("stop fall=" + zombie.fallDistance + "\n");
        return lines.toString();
    }

    static class VillageLevel extends ServerLevel {
        VillageLevel() { super(null, null, null, null, null, null, false, 0L, null, false, null, null, null, null, null, null); }
        boolean bright;
        boolean closeToVillage;
        Map<BlockPos, net.minecraft.world.level.block.state.BlockState> blocks;
        public boolean isBrightOutside() { return bright; }
        public boolean isCloseToVillage(BlockPos pos, int dist) { return closeToVillage; }
        public net.minecraft.world.level.block.state.BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState());
        }
    }

    static class VillageNav extends GroundPathNavigation {
        VillageNav() { super(null, null); }
        boolean done;
        Path movedPath;
        public boolean isDone() { return done; }
        public boolean moveTo(Path path, double speed) { movedPath = path; return true; }
    }

    static class VillageZombie extends Zombie {
        VillageZombie() { super(null, null); }
        VillageNav nav;
        public GroundPathNavigation getNavigation() { return nav; }
    }

    static String village() throws Exception {
        var level = fixture(VillageLevel.class);
        level.blocks = new HashMap<>();
        var zombie = fixture(VillageZombie.class);
        zombie.nav = fixture(VillageNav.class);
        set(Entity.class, zombie, "level", level);
        set(Entity.class, zombie, "dimensions", EntityDimensions.scalable(0.6f, 1.95f));
        set(Entity.class, zombie, "position", new Vec3(0.0, 64.0, 0.0));
        set(Entity.class, zombie, "blockPosition", new BlockPos(0, 64, 0));

        var goal = new MoveThroughVillageGoal(zombie, 1.0, true, 4, () -> true);
        var poiField = MoveThroughVillageGoal.class.getDeclaredField("poiPos");
        poiField.setAccessible(true);
        var visitedField = MoveThroughVillageGoal.class.getDeclaredField("visited");
        visitedField.setAccessible(true);
        var lines = new StringBuilder();

        // 1. onlyAtNight & isCloseToVillage gates
        level.bright = true;
        level.closeToVillage = true;
        lines.append("use bright " + goal.canUse() + "\n");
        level.bright = false;
        level.closeToVillage = false;
        lines.append("use far_village " + goal.canUse() + "\n");

        // 2. canContinueToUse: !nav.isDone() && !poiPos.closerToCenterThan(pos, bbWidth + 4.0)
        // poiPos = (10, 64, 10), center = (10.5, 64.5, 10.5), mob.y = 64.0 (dy = 0.5), bbWidth = 0.6 -> radius = 4.6
        var poi = new BlockPos(10, 64, 10);
        poiField.set(goal, poi);
        zombie.nav.done = true;
        set(Entity.class, zombie, "position", new Vec3(0.0, 64.0, 10.5));
        lines.append("cont nav_done " + goal.canContinueToUse() + "\n");
        zombie.nav.done = false;
        set(Entity.class, zombie, "position", new Vec3(10.5 - 4.55, 64.0, 10.5));
        lines.append("cont dist_4.55 " + goal.canContinueToUse() + "\n");
        set(Entity.class, zombie, "position", new Vec3(10.5 - 4.60, 64.0, 10.5));
        lines.append("cont dist_4.60 " + goal.canContinueToUse() + "\n");

        // 3. stop(): records poiPos only when nav.isDone() || closerToCenterThan(pos, 4.0)
        @SuppressWarnings("unchecked")
        List<BlockPos> visited = (List<BlockPos>) visitedField.get(goal);
        zombie.nav.done = false;
        set(Entity.class, zombie, "position", new Vec3(10.5 - 4.00, 64.0, 10.5));
        goal.stop();
        lines.append("stop far_active " + visited.size() + "\n");
        set(Entity.class, zombie, "position", new Vec3(10.5 - 3.90, 64.0, 10.5));
        goal.stop();
        lines.append("stop close_3.90 " + visited.size() + "\n");
        zombie.nav.done = true;
        set(Entity.class, zombie, "position", new Vec3(0.0, 64.0, 0.0));
        poiField.set(goal, new BlockPos(20, 64, 10));
        goal.stop();
        lines.append("stop done_far " + visited.size() + "\n");

        // 4. FIFO cap > 15 trimmed on next canUse() via updateVisited()
        visited.clear();
        for (int i = 0; i < 16; i++) {
            visited.add(new BlockPos(i, 64, 0));
        }
        level.bright = true;
        goal.canUse(); // calls updateVisited() BEFORE onlyAtNight check!
        lines.append("fifo size=" + visited.size() + " first=" + visited.get(0).getX() + " last=" + visited.get(visited.size() - 1).getX() + "\n");
        return lines.toString();
    }

    static class TargetLevel extends ServerLevel {
        TargetLevel() { super(null, null, null, null, null, null, false, 0L, null, false, null, null, null, null, null, null); }
        boolean universalAnger;
        net.minecraft.world.Difficulty diff = net.minecraft.world.Difficulty.NORMAL;
        List<LivingEntity> entities = new ArrayList<>();
        AABB lastAlertBox;
        public net.minecraft.world.Difficulty getDifficulty() { return diff; }
        public net.minecraft.world.level.gamerules.GameRules getGameRules() {
            var rules = new net.minecraft.world.level.gamerules.GameRules(
                net.minecraft.world.flag.FeatureFlags.VANILLA_SET);
            rules.set(net.minecraft.world.level.gamerules.GameRules.UNIVERSAL_ANGER, universalAnger, null);
            return rules;
        }
        @SuppressWarnings("unchecked")
        public <T extends Entity> List<T> getEntitiesOfClass(Class<T> clazz, AABB box, java.util.function.Predicate<? super T> pred) {
            lastAlertBox = box;
            List<T> out = new ArrayList<>();
            for (var e : entities) {
                if (clazz.isInstance(e) && box.intersects(e.getBoundingBox()) && pred.test((T) e)) {
                    out.add((T) e);
                }
            }
            return out;
        }
    }

    static class TargetSensing extends Sensing {
        TargetSensing() { super(null); }
        boolean visible;
        public boolean hasLineOfSight(Entity target) { return visible; }
    }

    static class TargetMob extends Zombie {
        TargetMob() { super(null, null); }
        TargetSensing sensing;
        LivingEntity curTarget;
        LivingEntity hurtBy;
        int hurtTs;
        double followRange = 16.0;
        RandomSource rng = RandomSource.create(1L);
        public Sensing getSensing() { return sensing; }
        public LivingEntity getTarget() { return curTarget; }
        public boolean setTarget(LivingEntity t, org.bukkit.event.entity.EntityTargetEvent.TargetReason r) {
            curTarget = t;
            return true;
        }
        public LivingEntity getLastHurtByMob() { return hurtBy; }
        public int getLastHurtByMobTimestamp() { return hurtTs; }
        public double getAttributeValue(Holder<net.minecraft.world.entity.ai.attributes.Attribute> attr) {
            return followRange;
        }
        public boolean canAttack(LivingEntity t) { return t.isAlive(); }
        public boolean isWithinHome(BlockPos p) { return true; }
        public RandomSource getRandom() { return rng; }
        public net.minecraft.world.scores.PlayerTeam getTeam() { return null; }
        public boolean considersEntityAsAlly(Entity e) { return false; }
    }

    static class TargetCandidate extends net.minecraft.world.entity.npc.villager.Villager {
        TargetCandidate() { super(null, null); }
        boolean alive = true;
        int tag;
        public boolean isAlive() { return alive; }
        public boolean canBeSeenByAnyone() { return alive; }
        public boolean canBeSeenAsEnemy() { return alive; }
        public net.minecraft.world.scores.PlayerTeam getTeam() { return null; }
        public boolean considersEntityAsAlly(Entity e) { return false; }
        public double getVisibilityPercent(Entity lookingEntity) { return 1.0; }
        public double getVisibilityPercent(ServerLevel level, Entity lookingEntity) { return 1.0; }
    }

    static class TargetTurtle extends net.minecraft.world.entity.animal.turtle.Turtle {
        TargetTurtle() { super(null, null); }
        boolean baby;
        boolean wet;
        public int getAge() { return baby ? -1 : 0; }
        public boolean isInWater() { return wet; }
    }

    static String targeting() throws Exception {
        var level = fixture(TargetLevel.class);
        level.entities = new ArrayList<>();
        level.diff = net.minecraft.world.Difficulty.NORMAL;
        level.universalAnger = false;

        var mob = fixture(TargetMob.class);
        mob.sensing = new TargetSensing();
        mob.followRange = 16.0;
        mob.rng = RandomSource.create(1L);
        set(Entity.class, mob, "type", EntityTypes.ZOMBIE);
        set(Entity.class, mob, "level", level);
        set(Entity.class, mob, "position", new Vec3(0.0, 0.0, 0.0));
        set(Entity.class, mob, "blockPosition", BlockPos.ZERO);
        set(Entity.class, mob, "dimensions", EntityDimensions.scalable(0.6f, 1.95f));
        set(Entity.class, mob, "bb", EntityDimensions.scalable(0.6f, 1.95f).makeBoundingBox(Vec3.ZERO));
        set(Entity.class, mob, "eyeHeight", 1.74f);

        var peerIn = fixture(TargetMob.class);
        peerIn.sensing = new TargetSensing();
        peerIn.followRange = 16.0;
        set(Entity.class, peerIn, "type", EntityTypes.ZOMBIE);
        set(Entity.class, peerIn, "level", level);
        set(Entity.class, peerIn, "position", new Vec3(16.8, 10.5, 0.0));
        set(Entity.class, peerIn, "blockPosition", new BlockPos(16, 10, 0));
        set(Entity.class, peerIn, "bb", EntityDimensions.scalable(0.6f, 1.95f).makeBoundingBox(new Vec3(16.8, 10.5, 0.0)));

        var peerOut = fixture(TargetMob.class);
        peerOut.sensing = new TargetSensing();
        peerOut.followRange = 16.0;
        set(Entity.class, peerOut, "type", EntityTypes.ZOMBIE);
        set(Entity.class, peerOut, "level", level);
        set(Entity.class, peerOut, "position", new Vec3(17.4, 0.0, 0.0));
        set(Entity.class, peerOut, "blockPosition", new BlockPos(17, 0, 0));
        set(Entity.class, peerOut, "bb", EntityDimensions.scalable(0.6f, 1.95f).makeBoundingBox(new Vec3(17.4, 0.0, 0.0)));

        var v1 = fixture(TargetCandidate.class);
        v1.alive = true;
        v1.tag = 1;
        set(Entity.class, v1, "type", EntityTypes.VILLAGER);
        set(Entity.class, v1, "level", level);
        set(Entity.class, v1, "position", new Vec3(4.0, 0.0, 0.0));
        set(Entity.class, v1, "blockPosition", new BlockPos(4, 0, 0));
        set(Entity.class, v1, "bb", EntityDimensions.scalable(0.6f, 1.95f).makeBoundingBox(new Vec3(4.0, 0.0, 0.0)));

        var v2 = fixture(TargetCandidate.class);
        v2.alive = true;
        v2.tag = 2;
        set(Entity.class, v2, "type", EntityTypes.VILLAGER);
        set(Entity.class, v2, "level", level);
        set(Entity.class, v2, "position", new Vec3(4.2, 1.74, 0.0));
        set(Entity.class, v2, "blockPosition", new BlockPos(4, 1, 0));
        set(Entity.class, v2, "bb", EntityDimensions.scalable(0.6f, 1.95f).makeBoundingBox(new Vec3(4.2, 1.74, 0.0)));

        level.entities.add(mob);
        level.entities.add(peerIn);
        level.entities.add(peerOut);
        level.entities.add(v1);
        level.entities.add(v2);

        var lines = new StringBuilder();
        // 1. NearestAttackableTargetGoal with mustSee=false (Zombie -> Villager):
        //    still checks LOS in canUse(), never forgets in canContinueToUse().
        var villagerGoal = new NearestAttackableTargetGoal<>(mob, TargetCandidate.class, 1, false, false, null);
        mob.sensing.visible = false;
        lines.append("villager_no_los_use " + villagerGoal.canUse() + "\n");
        mob.sensing.visible = true;
        boolean vUse = villagerGoal.canUse();
        villagerGoal.start();
        int pickedTag = mob.curTarget instanceof TargetCandidate tc ? tc.tag : -1;
        lines.append("villager_eye_rank " + vUse + " tag=" + pickedTag + "\n");
        mob.sensing.visible = false;
        boolean stayed200 = true;
        for (int i = 0; i < 200; i++) {
            stayed200 &= villagerGoal.canContinueToUse();
        }
        lines.append("villager_unseen_200 " + stayed200 + "\n");

        // 2. NearestAttackableTargetGoal with mustSee=true: 30 unseen checks (unseenMemoryTicks=60)
        var mustSeeGoal = new NearestAttackableTargetGoal<>(mob, TargetCandidate.class, 1, true, false, null);
        mob.sensing.visible = true;
        if (!mustSeeGoal.canUse()) throw new AssertionError();
        mustSeeGoal.start();
        mob.sensing.visible = false;
        int unseenLimit = 0;
        while (mustSeeGoal.canContinueToUse()) unseenLimit++;
        lines.append("nearest_unseen_limit " + unseenLimit + "\n");

        // 3. HurtByTargetGoal: canUse ignores LOS and range, dedups timestamp, unseen=150, alert AABB
        var farAttacker = fixture(TargetCandidate.class);
        farAttacker.alive = true;
        set(Entity.class, farAttacker, "type", EntityTypes.VILLAGER);
        set(Entity.class, farAttacker, "level", level);
        set(Entity.class, farAttacker, "position", new Vec3(50.0, 0.0, 0.0));
        set(Entity.class, farAttacker, "blockPosition", new BlockPos(50, 0, 0));
        set(Entity.class, farAttacker, "bb", EntityDimensions.scalable(0.6f, 1.95f).makeBoundingBox(new Vec3(50.0, 0.0, 0.0)));
        var hurtGoal = new HurtByTargetGoal(mob).setAlertOthers(net.minecraft.world.entity.monster.zombie.ZombifiedPiglin.class);
        mob.sensing.visible = false;
        mob.hurtBy = farAttacker;
        mob.hurtTs = 10;
        boolean hurtFarUse = hurtGoal.canUse();
        hurtGoal.start();
        boolean hurtSameTs = hurtGoal.canUse();
        boolean hurtFarCont = hurtGoal.canContinueToUse();
        var box = level.lastAlertBox;
        lines.append("hurt_far use=" + hurtFarUse + " same_ts=" + hurtSameTs + " cont=" + hurtFarCont
            + " peer_in=" + (peerIn.curTarget == farAttacker) + " peer_out=" + (peerOut.curTarget == farAttacker)
            + " alert=" + box.minX + "," + box.minY + "," + box.minZ + "," + box.maxX + "," + box.maxY + "," + box.maxZ + "\n");
        mob.hurtBy = v1;
        mob.hurtTs = 20;
        if (!hurtGoal.canUse()) throw new AssertionError();
        hurtGoal.start();
        int hurtUnseen = 0;
        while (hurtGoal.canContinueToUse()) hurtUnseen++;
        lines.append("hurt_unseen_limit " + hurtUnseen + "\n");

        // 4. Turtle.BABY_ON_LAND_SELECTOR
        var turtle = fixture(TargetTurtle.class);
        for (boolean baby : new boolean[]{false, true}) {
            for (boolean wet : new boolean[]{false, true}) {
                turtle.baby = baby;
                turtle.wet = wet;
                boolean ok = net.minecraft.world.entity.animal.turtle.Turtle.BABY_ON_LAND_SELECTOR.test(turtle, level);
                lines.append("turtle baby=" + baby + " wet=" + wet + " " + ok + "\n");
            }
        }
        return lines.toString();
    }

    static String grazing() throws Exception {
        var pasture = fixture(Pasture.class);
        var mob = fixture(Grazer.class);
        mob.navigation = fixture(ParentNavigation.class);
        set(Entity.class, mob, "level", pasture);
        var lines = new StringBuilder();
        for (int seed : new int[]{1, 42, 73, 1000}) {
            for (int age : new int[]{0, -1}) {
                mob.age = age;
                mob.random = RandomSource.create(seed);
                var goal = new EatBlockGoal(mob);
                pasture.grass = true;
                pasture.event = 0;
                int attempts = 1;
                while (!goal.canUse()) {
                    if (++attempts > 10000) throw new AssertionError();
                }
                mob.navigation.requested = true;
                goal.start();
                if (mob.navigation.requested) throw new AssertionError();
                pasture.grass = false;
                int ticks = 0, checked = 0;
                while (goal.canContinueToUse()) {
                    pasture.reads = 0;
                    goal.tick();
                    if (++ticks > 40) throw new AssertionError();
                    if (pasture.reads != 0) checked = ticks;
                }
                lines.append(seed + " " + age + " " + attempts + " " + pasture.event + " " + ticks + " " + checked + "\n");
            }
        }
        return lines.toString();
    }

    static class SwellSensing extends Sensing {
        SwellSensing() { super(null); }
        boolean visible;
        public boolean hasLineOfSight(Entity target) { return visible; }
    }

    static class TestCreeper extends Creeper {
        TestCreeper() { super(null, null); }
        int direction;
        LivingEntity victim;
        ParentNavigation navigation;
        SwellSensing sensing;
        public int getSwellDir() { return direction; }
        public void setSwellDir(int value) { direction = value; }
        public LivingEntity getTarget() { return victim; }
        public Sensing getSensing() { return sensing; }
        public GroundPathNavigation getNavigation() { return navigation; }
    }

    static String swell() throws Exception {
        var lines = new StringBuilder();
        var mob = fixture(TestCreeper.class);
        mob.navigation = fixture(ParentNavigation.class);
        mob.sensing = new SwellSensing();
        var target = fixture(Body.class);
        set(Entity.class, mob, "position", Vec3.ZERO);
        var goal = new SwellGoal(mob);
        for (double distance : new double[]{2.999, 3, 7, 7.001}) {
            set(Entity.class, target, "position", new Vec3(distance, 0, 0));
            for (int flags = 0; flags < 8; flags++) {
                mob.direction = (flags & 1) != 0 ? 1 : -1;
                target.alive = (flags & 2) != 0;
                mob.sensing.visible = (flags & 4) != 0;
                mob.victim = target;
                lines.append(distance + " " + flags + " " + goal.canUse());
                mob.navigation.requested = true;
                goal.start();
                if (mob.navigation.requested) throw new AssertionError();
                mob.victim = null; // A running goal still checks its original target.
                goal.tick();
                lines.append(" " + mob.direction + " " + goal.canContinueToUse() + "\n");
                goal.stop();
            }
        }
        return lines.toString();
    }

    static String temptation() throws Exception {
        var lines = new StringBuilder();
        var cow = fixture(TestCow.class);
        var target = fixture(TestCow.class);
        cow.navigation = fixture(ParentNavigation.class);
        cow.looks = new LookControl(cow);
        set(Entity.class, cow, "position", Vec3.ZERO);
        set(Entity.class, target, "eyeHeight", 1.5f);
        var cooldown = TemptGoal.class.getDeclaredField("calmDown");
        cooldown.setAccessible(true);
        for (double speed : new double[]{1.0, 1.1, 1.2, 1.25}) {
            var goal = new TemptGoal(cow, speed, item -> true, false);
            cow.navigation.expectedSpeed = speed;
            set(TemptGoal.class, goal, "player", target);
            set(Entity.class, target, "position", Vec3.ZERO);
            goal.start();
            lines.append(speed);
            for (double distance : new double[]{2.499, 2.5, 10}) {
                set(Entity.class, target, "position", new Vec3(distance, 0, 0));
                cow.navigation.requested = distance < 2.5;
                goal.tick();
                lines.append(" ").append(cow.navigation.requested);
            }
            goal.stop();
            int checks = 0;
            while (cooldown.getInt(goal) > 0) {
                if (goal.canUse() || ++checks > 100) throw new AssertionError();
            }
            lines.append(" ").append(cow.navigation.requested).append(" ").append(checks).append("\n");
        }
        return lines.toString();
    }

    static String breeding() throws Exception {
        var lines = new StringBuilder();
        var cow = fixture(TestCow.class);
        cow.navigation = fixture(ParentNavigation.class);
        cow.navigation.expectedSpeed = 1.0;
        cow.looks = new LookControl(cow);
        set(Entity.class, cow, "position", Vec3.ZERO);
        var mate = fixture(TestCow.class);
        for (double distance : new double[]{0.5, 2.999, 3, 8, 9}) {
            set(Entity.class, mate, "position", new Vec3(distance, 0, 0));
            // Supply the selected mate without a world and intercept the birth.
            var goal = fixture(TestBreed.class);
            set(BreedGoal.class, goal, "animal", cow);
            set(BreedGoal.class, goal, "partner", mate);
            set(BreedGoal.class, goal, "speedModifier", 1.0);
            lines.append(distance);
            for (int flags = 0; flags < 8; ++flags) {
                mate.alive = (flags & 1) != 0;
                mate.love = (flags & 2) != 0;
                mate.panic = (flags & 4) != 0;
                lines.append(" ").append(goal.canContinueToUse());
            }
            mate.panic = false;
            int ticks = 0;
            while (!goal.born && goal.canContinueToUse()) {
                cow.navigation.requested = false;
                goal.tick();
                if (!cow.navigation.requested || ++ticks > 60) throw new AssertionError();
            }
            lines.append(" ").append(ticks).append(" ").append(goal.born).append("\n");
        }
        return lines.toString();
    }

    static String parent() throws Exception {
        var calf = fixture(TestCow.class);
        var adult = fixture(TestCow.class);
        calf.navigation = fixture(ParentNavigation.class);
        calf.navigation.expectedSpeed = 1.25;
        set(Entity.class, calf, "position", Vec3.ZERO);
        var goal = new FollowParentGoal(calf, 1.25);
        // Inject the result of the spatial query. The goal owns continuation and cadence.
        set(FollowParentGoal.class, goal, "parent", adult);
        var lines = new StringBuilder();
        for (double distance : new double[]{2.99, 3, 8, 16, 16.01}) {
            set(Entity.class, adult, "position", new Vec3(distance, 0, 0));
            for (int age : new int[]{-1, 0}) {
                calf.age = age;
                for (boolean alive : new boolean[]{false, true}) {
                    adult.alive = alive;
                    lines.append(distance).append(" ").append(age).append(" ").append(alive).append(" ");
                    goal.start();
                    if (goal.canContinueToUse()) {
                        for (int i = 0; i < 12; ++i) {
                            calf.navigation.requested = false;
                            goal.tick();
                            lines.append(calf.navigation.requested ? '1' : '0');
                        }
                    } else lines.append("-");
                    lines.append("\n");
                }
            }
        }
        return lines.toString();
    }

    static PathfindingContext context(Body body) {
        var level = (CollisionGetter) Proxy.newProxyInstance(AiRuntimeTrace.class.getClassLoader(),
            new Class[]{CollisionGetter.class}, (obj, method, args) -> {
                switch (method.getName()) {
                    case "getMinY": return -64;
                    case "getBlockStateIfLoaded":
                    case "getBlockState":
                    case "getFluidState":
                        var p = (BlockPos) args[0];
                        int x = p.getX(), y = p.getY(), z = p.getZ();
                        var block = y < -48 || (x == 6 && z == 6 && y < -43) ? Blocks.STONE
                            : body.wet && x >= 2 && x <= 12 && z >= 2 && z <= 10 && y <= -45
                            ? Blocks.WATER : Blocks.AIR;
                        var state = block.defaultBlockState();
                        return method.getName().equals("getFluidState") ? state.getFluidState() : state;
                    default: throw new AssertionError(method);
                }
            });
        return new PathfindingContext(level, body);
    }

    static String terrain(String name, NodeEvaluator evaluator, float width, float height, int y, boolean wet) throws Exception {
        var body = fixture(Body.class);
        body.costs = new EnumMap<>(PathType.class);
        // WaterAnimal sets WATER to zero for cod. AmphibiousNodeEvaluator
        // configures the corresponding costs in prepare().
        if (evaluator instanceof SwimNodeEvaluator) body.setPathfindingMalus(PathType.WATER, 0);
        body.wet = wet;
        body.onGround = y == -48;
        var start = new Vec3(3.5, y, 6.5);
        set(Entity.class, body, "position", start);
        set(Entity.class, body, "blockPosition", BlockPos.containing(start));
        set(Entity.class, body, "dimensions", EntityDimensions.scalable(width, height));
        set(Entity.class, body, "bb", EntityDimensions.scalable(width, height).makeBoundingBox(start));
        var path = new PathFinder(evaluator, 512).findPath(null, body, Set.of(new BlockPos(10, y, 6)), 32, 0, 1);
        var line = new StringBuilder(name);
        for (int i = 0; i < path.getNodeCount(); ++i) {
            var node = path.getNode(i);
            line.append(" ").append(node.x).append(",").append(node.y).append(",").append(node.z);
        }
        return line.append("\n").toString();
    }

    static class TestSpider extends Spider {
        TestSpider() { super(null, null); }
        float light;
        boolean ridingPassenger;
        LivingEntity curTarget;
        LivingEntity lastHurt;
        int lastHurtTs;
        RandomSource rng;
        PathNavigation nav;
        Sensing sensing;
        public float getLightLevelDependentMagicValue() { return light; }
        public LivingEntity getTarget() { return curTarget; }
        public void setTarget(LivingEntity t) { curTarget = t; }
        public boolean setTarget(LivingEntity t, org.bukkit.event.entity.EntityTargetEvent.TargetReason r) { curTarget = t; return true; }
        public LivingEntity getLastHurtByMob() { return lastHurt; }
        public int getLastHurtByMobTimestamp() { return lastHurtTs; }
        public RandomSource getRandom() { return rng; }
        public PathNavigation getNavigation() { return nav; }
        public Sensing getSensing() { return sensing; }
        public boolean isAlive() { return true; }
        public boolean canAttack(LivingEntity t) { return t != null && t.isAlive(); }
        public double getAttributeValue(Holder<net.minecraft.world.entity.ai.attributes.Attribute> a) { return 16.0; }
        public boolean isWithinHome(BlockPos p) { return true; }
        public boolean isVehicle() { return ridingPassenger; }
        public LivingEntity getControllingPassenger() { return null; }
        public void setAggressive(boolean a) {}
        public net.minecraft.world.scores.PlayerTeam getTeam() { return null; }
        public boolean considersEntityAsAlly(Entity e) { return false; }
        public LookControl getLookControl() {
            return new LookControl(this) {
                public void setLookAt(Entity e, float a, float b) {}
            };
        }
        public void swingForAttack(net.minecraft.world.InteractionHand h) {}
        public boolean doHurtTarget(ServerLevel l, Entity e) { return true; }
        public boolean isUsingItem() { return false; }
        public net.minecraft.world.item.ItemStack getItemBySlot(EquipmentSlot s) {
            return net.minecraft.world.item.ItemStack.EMPTY;
        }
    }

    static class SpiderTargetBody extends LivingEntity {
        SpiderTargetBody() { super(null, null); }
        public boolean isAlive() { return true; }
        public boolean isInvulnerable() { return false; }
        public boolean isAttackable() { return true; }
        public net.minecraft.world.scores.PlayerTeam getTeam() { return null; }
        public boolean considersEntityAsAlly(Entity e) { return false; }
        public net.minecraft.world.item.ItemStack getItemBySlot(EquipmentSlot s) {
            return net.minecraft.world.item.ItemStack.EMPTY;
        }
        public void setItemSlot(EquipmentSlot s, net.minecraft.world.item.ItemStack st) {}
        public HumanoidArm getMainArm() { return HumanoidArm.RIGHT; }
    }

    static class SpiderNav extends GroundPathNavigation {
        SpiderNav() { super(null, null); }
        public Path createPath(Entity e, int r) { return null; }
        public boolean moveTo(Path p, double s) { return true; }
        public boolean isDone() { return false; }
        public void stop() {}
    }

    static String spider() throws Exception {
        var lines = new StringBuilder();
        var level = fixture(ServerLevel.class);
        long[] time = {100};
        var data = Proxy.newProxyInstance(AiRuntimeTrace.class.getClassLoader(),
            new Class[]{WritableLevelData.class}, (o, m, a) -> {
                if (m.getName().equals("getGameTime")) return time[0];
                return null;
            });
        set(Level.class, level, "levelData", data);

        var mob = fixture(TestSpider.class);
        set(Entity.class, mob, "level", level);
        set(Entity.class, mob, "type", EntityTypes.SPIDER);
        set(Entity.class, mob, "posLock", new Object());
        set(Entity.class, mob, "deltaMovement", Vec3.ZERO);
        set(Entity.class, mob, "position", Vec3.ZERO);
        set(Entity.class, mob, "blockPosition", BlockPos.ZERO);
        set(Entity.class, mob, "bb", new AABB(-0.7, 0, -0.7, 0.7, 0.9, 0.7));
        mob.nav = fixture(SpiderNav.class);
        mob.sensing = new SwellSensing() { { visible = true; } };

        var target = fixture(SpiderTargetBody.class);
        set(Entity.class, target, "level", level);
        set(Entity.class, target, "type", EntityTypes.IRON_GOLEM);
        set(Entity.class, target, "blockPosition", new BlockPos(1, 0, 0));
        set(Entity.class, target, "bb", new AABB(0.7, 0, -0.3, 1.3, 1.8, 0.3));

        // LeapAtTargetGoal bounds, RNG cadence (reducedTickDelay(5) == 3), and velocity vector.
        var leap = new LeapAtTargetGoal(mob, 0.4F);
        mob.curTarget = target;
        for (double dist : new double[]{1.999, 2.0, 4.0, 4.001}) {
            set(Entity.class, target, "position", new Vec3(dist, 0, 0));
            for (boolean ground : new boolean[]{false, true}) {
                set(Entity.class, mob, "onGround", ground);
                mob.rng = RandomSource.create(42L);
                StringBuilder hits = new StringBuilder();
                for (int i = 0; i < 6; i++) hits.append(leap.canUse() ? '1' : '0');
                lines.append("leap ").append(dist).append(" ").append(ground).append(" ")
                    .append(hits).append(" ").append(leap.canContinueToUse()).append("\n");
            }
        }
        set(Entity.class, target, "position", new Vec3(2.4, 0, 1.8));
        set(Entity.class, mob, "onGround", true);
        mob.rng = RandomSource.create(42L);
        mob.setDeltaMovement(new Vec3(0.1, 0.0, -0.05));
        while (!leap.canUse()) {}
        leap.start();
        var vel = mob.getDeltaMovement();
        lines.append(String.format(Locale.ROOT, "leap_vel %.9f %.9f %.9f%n", vel.x, vel.y, vel.z));

        // SpiderAttackGoal: isVehicle guard, light threshold 0.49 vs 0.50, and HurtBy vs Nearest retention.
        var attackCls = Class.forName("net.minecraft.world.entity.monster.spider.Spider$SpiderAttackGoal");
        var attackCtor = attackCls.getDeclaredConstructor(Spider.class);
        attackCtor.setAccessible(true);
        var attack = (net.minecraft.world.entity.ai.goal.Goal) attackCtor.newInstance(mob);
        set(Entity.class, target, "position", new Vec3(1.0, 0, 0));
        for (boolean riding : new boolean[]{true, false}) {
            mob.ridingPassenger = riding;
            time[0] += 25;
            lines.append("vehicle ").append(riding).append(" ").append(attack.canUse()).append("\n");
        }
        mob.ridingPassenger = false;
        for (float light : new float[]{0.49f, 0.50f}) {
            mob.light = light;
            mob.curTarget = target;
            mob.rng = RandomSource.create(12345L);
            int dropAt = -1;
            for (int i = 0; i < 200; i++) {
                if (!attack.canContinueToUse()) {
                    dropAt = i;
                    break;
                }
            }
            lines.append("disengage ").append(light).append(" ").append(dropAt).append(" ")
                .append(mob.curTarget == null).append("\n");
        }

        // HurtByTargetGoal latches targetMob and restores mob.target on the next full selector pass.
        mob.light = 1.0f;
        mob.curTarget = null;
        mob.lastHurt = target;
        mob.lastHurtTs = 1;
        mob.rng = RandomSource.create(12345L);
        var targetSel = new GoalSelector();
        var goalSel = new GoalSelector();
        targetSel.addGoal(1, new HurtByTargetGoal(mob));
        goalSel.addGoal(4, (net.minecraft.world.entity.ai.goal.Goal) attackCtor.newInstance(mob));
        int drops = 0, restored = 0;
        boolean wasNull = false;
        for (int t = 0; t < 200; t++) {
            time[0] = 1000 + t * 2L;
            targetSel.tick();
            boolean afterTarget = mob.getTarget() != null;
            if (wasNull && afterTarget) restored++;
            goalSel.tick();
            boolean afterGoal = mob.getTarget() != null;
            if (afterTarget && !afterGoal) drops++;
            wasNull = !afterGoal;
        }
        lines.append("hurt_retains ").append(drops).append(" ").append(restored).append(" ")
            .append(mob.getTarget() != null).append("\n");
        return lines.toString();
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var dir = java.nio.file.Path.of(args[0]);
        Files.writeString(dir.resolve("brain.txt"), brain());
        Files.writeString(dir.resolve("float.txt"), floating());
        Files.writeString(dir.resolve("parent.txt"), parent());
        Files.writeString(dir.resolve("breeding.txt"), breeding());
        Files.writeString(dir.resolve("temptation.txt"), temptation());
        Files.writeString(dir.resolve("idle.txt"), idle());
        Files.writeString(dir.resolve("looking.txt"), looking());
        Files.writeString(dir.resolve("escape.txt"), escape());
        Files.writeString(dir.resolve("spear.txt"), spear());
        Files.writeString(dir.resolve("swell.txt"), swell());
        Files.writeString(dir.resolve("grazing.txt"), grazing());
        // Bootstrap alone does not load datapack fluid tags.
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bind.setAccessible(true);
        bind.invoke(Fluids.WATER.builtInRegistryHolder(), List.of(FluidTags.WATER));
        var lines = terrain("walk", new WalkNodeEvaluator() {
            public void prepare(PathNavigationRegion level, Mob mob) {
                super.prepare(level, mob);
                currentContext = context((Body) mob);
            }
        }, 0.6f, 1.95f, -48, false) + terrain("swim", new SwimNodeEvaluator(false) {
            public void prepare(PathNavigationRegion level, Mob mob) {
                super.prepare(level, mob);
                currentContext = context((Body) mob);
            }
        }, 0.5f, 0.3f, -47, true) + terrain("amphibious", new AmphibiousNodeEvaluator(false) {
            public void prepare(PathNavigationRegion level, Mob mob) {
                super.prepare(level, mob);
                currentContext = context((Body) mob);
            }
        }, 0.6f, 1.95f, -47, true) + terrain("fly", new FlyNodeEvaluator() {
            public void prepare(PathNavigationRegion level, Mob mob) {
                super.prepare(level, mob);
                currentContext = context((Body) mob);
            }
        }, 0.6f, 1.8f, -46, false);
        Files.writeString(dir.resolve("panic.txt"), panic());
        Files.writeString(dir.resolve("strolling.txt"), strolling());
        Files.writeString(dir.resolve("avoidance.txt"), avoidance());
        Files.writeString(dir.resolve("sunlight.txt"), sunlight());
        Files.writeString(dir.resolve("melee.txt"), melee());
        Files.writeString(dir.resolve("bow.txt"), bow());
        Files.writeString(dir.resolve("spear_kinetic.txt"), spearKinetic());
        Files.writeString(dir.resolve("door.txt"), door());
        Files.writeString(dir.resolve("turtle_egg.txt"), turtleEgg());
        Files.writeString(dir.resolve("village.txt"), village());
        Files.writeString(dir.resolve("targeting.txt"), targeting());
        Files.writeString(dir.resolve("spider.txt"), spider());
        Files.writeString(dir.resolve("terrain.txt"), lines);
    }
}
