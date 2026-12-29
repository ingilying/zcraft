import java.util.ArrayList;
import java.util.EnumSet;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import net.minecraft.core.BlockPos;
import net.minecraft.util.Mth;
import net.minecraft.world.entity.Mob;
import net.minecraft.world.entity.ai.control.Control;
import net.minecraft.world.entity.ai.control.MoveControl;
import net.minecraft.world.entity.ai.goal.Goal;
import net.minecraft.world.entity.ai.goal.GoalSelector;
import net.minecraft.world.level.PathNavigationRegion;
import net.minecraft.world.level.pathfinder.Node;
import net.minecraft.world.level.pathfinder.NodeEvaluator;
import net.minecraft.world.level.pathfinder.Path;
import net.minecraft.world.level.pathfinder.PathFinder;
import net.minecraft.world.level.pathfinder.PathType;
import net.minecraft.world.level.pathfinder.PathfindingContext;
import net.minecraft.world.level.pathfinder.Target;
import static net.minecraft.world.entity.ai.goal.Goal.Flag.*;

// Run with the patched paper-server jar first on the class path.
public class AiGoalTrace {
    static final List<String> events = new ArrayList<>();

    static final class Probe extends Goal {
        final String name;
        final boolean interruptible;
        boolean enabled = true;

        Probe(String name, Flag first, Flag... rest) {
            this(name, true, first, rest);
        }

        Probe(String name, boolean interruptible, Flag first, Flag... rest) {
            this.name = name;
            this.interruptible = interruptible;
            setFlags(EnumSet.of(first, rest));
        }

        public boolean isInterruptable() { return interruptible; }
        public boolean canUse() { events.add("?" + name); return enabled; }
        public boolean canContinueToUse() { events.add("=" + name); return enabled; }
        public void start() { events.add("+" + name); }
        public void stop() { events.add("-" + name); }
        public boolean requiresUpdateEveryTick() { return name.equals("melee"); }
        public void tick() { events.add("*" + name); }
        static int delay(int ticks) { return reducedTickDelay(ticks); }
    }

    static void controls() {
        var move = new MoveControl<Mob>(null) {
            float step(float a, float b, float max) { return rotlerp(a, b, max); }
        };
        Control control = new Control() {};
        float[][] rotlerpCases = {
            {0.0F, 180.0F, 90.0F},
            {0.0F, -180.0F, 90.0F},
            {350.0F, 20.0F, 90.0F},
            {10.0F, 340.0F, 90.0F},
            {45.0F, 225.0F, 90.0F},
            {170.0F, -170.0F, 15.0F},
            {-10.0F, 10.0F, 90.0F},
        };
        for (float[] c : rotlerpCases) {
            System.out.printf(Locale.ROOT, "rotlerp %.4f %.4f %.4f %.4f%n",
                c[0], c[1], c[2], move.step(c[0], c[1], c[2]));
        }
        float[][] rotateCases = {
            {0.0F, 90.0F, 10.0F},
            {170.0F, -170.0F, 15.0F},
            {-170.0F, 170.0F, 15.0F},
            {0.0F, -45.0F, 40.0F},
            {30.0F, 35.0F, 10.0F},
        };
        for (float[] c : rotateCases) {
            System.out.printf(Locale.ROOT, "rotateTowards %.4f %.4f %.4f %.4f%n",
                c[0], c[1], c[2], control.rotateTowards(c[0], c[1], c[2]));
        }
        float[][] clampCases = {
            {120.0F, 0.0F, 75.0F},
            {-120.0F, 0.0F, 75.0F},
            {50.0F, 0.0F, 75.0F},
            {170.0F, -170.0F, 75.0F},
            {-170.0F, 10.0F, 75.0F},
        };
        for (float[] c : clampCases) {
            System.out.printf(Locale.ROOT, "rotateIfNecessary %.4f %.4f %.4f %.4f%n",
                c[0], c[1], c[2], Mth.rotateIfNecessary(c[0], c[1], c[2]));
        }
        // Replay LookControl's 2-tick cooldown, pitch reset, 10 deg/tick return, and 75 deg nav clamp.
        float headYaw = 0.0F;
        float bodyYaw = 0.0F;
        float pitch = 15.0F;
        int lookCooldown = 2;
        double xd = 3.0;
        double yd = 2.0;
        double zd = 3.0;
        double sd = Math.sqrt(xd * xd + zd * zd);
        float yRotD = (float)(Mth.atan2(zd, xd) * 180.0F / (float)Math.PI) - 90.0F;
        float xRotD = (float)(-(Mth.atan2(yd, sd) * 180.0F / (float)Math.PI));
        for (int step = 1; step <= 5; step++) {
            boolean navDone = step != 4;
            if (!navDone) {
                bodyYaw = 150.0F;
            }
            pitch = 0.0F;
            if (lookCooldown > 0) {
                lookCooldown--;
                headYaw = control.rotateTowards(headYaw, yRotD, 60.0F);
                pitch = control.rotateTowards(pitch, xRotD, 40.0F);
            } else {
                headYaw = control.rotateTowards(headYaw, bodyYaw, 10.0F);
            }
            if (!navDone) {
                headYaw = Mth.rotateIfNecessary(headYaw, bodyYaw, 75.0F);
            }
            System.out.printf(Locale.ROOT, "look %d %.4f %.4f %.4f%n", step, bodyYaw, headYaw, pitch);
        }
        StringBuilder delays = new StringBuilder();
        for (int t = 0; t <= 15; t++) {
            if (t > 0) delays.append(',');
            delays.append(Probe.delay(t));
        }
        System.out.println("reducedTickDelay " + delays);
    }

    static final class GridEvaluator extends NodeEvaluator {
        final BlockPos start;
        final Map<Long, Float> malusMap;
        final boolean allowDiagonals;

        GridEvaluator(BlockPos start, Map<Long, Float> malusMap, boolean allowDiagonals) {
            this.start = start;
            this.malusMap = malusMap;
            this.allowDiagonals = allowDiagonals;
        }

        @Override
        public void prepare(PathNavigationRegion level, Mob entity) {
            this.nodes.clear();
        }

        @Override
        public void done() {
            this.nodes.clear();
        }

        @Override
        public Node getStart() {
            Node n = this.getNode(start.getX(), start.getY(), start.getZ());
            n.type = PathType.WALKABLE;
            n.costMalus = malusMap.getOrDefault(start.asLong(), 0.0F);
            return n;
        }

        @Override
        public Target getTarget(double x, double y, double z) {
            return this.getTargetNodeAt(x, y, z);
        }

        private float cellMalus(int x, int y, int z) {
            return malusMap.getOrDefault(BlockPos.asLong(x, y, z), 0.0F);
        }

        @Override
        public int getNeighbors(Node[] out, Node pos) {
            int count = 0;
            int[][] cardinals = {{0, -1}, {1, 0}, {0, 1}, {-1, 0}};
            boolean[] pass = new boolean[4];
            for (int i = 0; i < 4; i++) {
                int nx = pos.x + cardinals[i][0];
                int nz = pos.z + cardinals[i][1];
                float m = cellMalus(nx, pos.y, nz);
                if (m >= 0.0F) {
                    pass[i] = true;
                    Node n = this.getNode(nx, pos.y, nz);
                    n.type = m > 0.0F ? PathType.WATER : PathType.WALKABLE;
                    n.costMalus = Math.max(n.costMalus, m);
                    if (!n.closed) {
                        out[count++] = n;
                    }
                }
            }
            if (allowDiagonals) {
                for (int i = 0; i < 4; i++) {
                    int j = (i + 1) % 4;
                    if (pass[i] && pass[j]) {
                        int nx = pos.x + cardinals[i][0] + cardinals[j][0];
                        int nz = pos.z + cardinals[i][1] + cardinals[j][1];
                        float m = cellMalus(nx, pos.y, nz);
                        if (m >= 0.0F) {
                            Node n = this.getNode(nx, pos.y, nz);
                            n.type = m > 0.0F ? PathType.WATER : PathType.WALKABLE;
                            n.costMalus = Math.max(n.costMalus, m);
                            if (!n.closed) {
                                out[count++] = n;
                            }
                        }
                    }
                }
            }
            return count;
        }

        @Override
        public PathType getPathTypeOfMob(PathfindingContext ctx, int x, int y, int z, Mob mob) {
            return cellMalus(x, y, z) < 0.0F ? PathType.BLOCKED : PathType.WALKABLE;
        }

        @Override
        public PathType getPathType(PathfindingContext ctx, int x, int y, int z) {
            return cellMalus(x, y, z) < 0.0F ? PathType.BLOCKED : PathType.WALKABLE;
        }
    }

    static String formatPath(Path p) {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < p.getNodeCount(); i++) {
            if (i > 0) sb.append(';');
            Node n = p.getNode(i);
            sb.append(n.x).append(',').append(n.y).append(',').append(n.z);
        }
        return String.format(Locale.ROOT, "%b %.4f %s", p.canReach(), p.getDistToTarget(), sb);
    }

    static void navigation() {
        // 1. All Paper PathType default malus values directly from compiled PathType enum.
        for (PathType pt : PathType.values()) {
            System.out.printf(Locale.ROOT, "pathtype %s %.1f%n", pt.name(), pt.getMalus());
        }

        // 2. Compiled Paper PathFinder scenarios: malus detour, reachRange=1, sealed partial, maxPathLength.
        Map<Long, Float> hazardGrid = new HashMap<>();
        for (int z = -1; z <= 3; z++) {
            if (z >= 0 && z <= 2) {
                hazardGrid.put(BlockPos.asLong(2, 0, z), 8.0F);
            }
        }
        // Bound grid to x in -2..8, z in -3..5.
        for (int x = -3; x <= 9; x++) {
            hazardGrid.put(BlockPos.asLong(x, 0, -4), -1.0F);
            hazardGrid.put(BlockPos.asLong(x, 0, 6), -1.0F);
        }
        for (int z = -4; z <= 6; z++) {
            hazardGrid.put(BlockPos.asLong(-3, 0, z), -1.0F);
            hazardGrid.put(BlockPos.asLong(9, 0, z), -1.0F);
        }

        PathFinder pfDetour = new PathFinder(new GridEvaluator(new BlockPos(0, 0, 1), hazardGrid, true), 256);
        Path detour = pfDetour.findPath(null, null, Set.of(new BlockPos(4, 0, 1)), 16.0F, 0, 1.0F);
        System.out.println("path detour " + formatPath(detour));

        PathFinder pfReach1 = new PathFinder(new GridEvaluator(new BlockPos(0, 0, 1), hazardGrid, true), 256);
        Path reach1 = pfReach1.findPath(null, null, Set.of(new BlockPos(4, 0, 1)), 16.0F, 1, 1.0F);
        System.out.println("path reach1 " + formatPath(reach1));

        Map<Long, Float> blockedGoalGrid = new HashMap<>(hazardGrid);
        blockedGoalGrid.put(BlockPos.asLong(4, 0, 1), -1.0F);
        PathFinder pfReach1Blocked = new PathFinder(new GridEvaluator(new BlockPos(0, 0, 1), blockedGoalGrid, true), 256);
        Path reach1Blocked = pfReach1Blocked.findPath(null, null, Set.of(new BlockPos(4, 0, 1)), 16.0F, 1, 1.0F);
        System.out.println("path reach1_blocked " + formatPath(reach1Blocked));

        Map<Long, Float> sealedGrid = new HashMap<>();
        for (int x = -1; x <= 3; x++) {
            sealedGrid.put(BlockPos.asLong(x, 0, -1), -1.0F);
            sealedGrid.put(BlockPos.asLong(x, 0, 3), -1.0F);
        }
        for (int z = -1; z <= 3; z++) {
            sealedGrid.put(BlockPos.asLong(-1, 0, z), -1.0F);
            sealedGrid.put(BlockPos.asLong(3, 0, z), -1.0F);
        }
        PathFinder pfPartial = new PathFinder(new GridEvaluator(new BlockPos(0, 0, 1), sealedGrid, true), 256);
        Path partial = pfPartial.findPath(null, null, Set.of(new BlockPos(6, 0, 1)), 16.0F, 0, 1.0F);
        System.out.println("path partial " + formatPath(partial));

        Map<Long, Float> corridor = new HashMap<>();
        for (int x = -1; x <= 21; x++) {
            corridor.put(BlockPos.asLong(x, 0, -1), -1.0F);
            corridor.put(BlockPos.asLong(x, 0, 1), -1.0F);
        }
        corridor.put(BlockPos.asLong(-1, 0, 0), -1.0F);
        PathFinder pfLimit = new PathFinder(new GridEvaluator(new BlockPos(0, 0, 0), corridor, false), 256);
        Path limit = pfLimit.findPath(null, null, Set.of(new BlockPos(20, 0, 0)), 5.0F, 0, 1.0F);
        System.out.println("path limit " + formatPath(limit));

        // 3. BodyRotationControl exact 22-tick alignment & movement snap trace using Paper's Mth.rotateIfNecessary.
        float bodyYaw = 0.0F;
        float headYaw = -90.0F;
        float lastStableHead = 0.0F;
        int headStableTime = 0;
        for (int tick = 1; tick <= 22; tick++) {
            boolean moving = tick == 22;
            float yaw = moving ? 45.0F : 0.0F;
            if (moving) {
                bodyYaw = yaw;
                headYaw = Mth.rotateIfNecessary(headYaw, bodyYaw, 75.0F);
                lastStableHead = headYaw;
                headStableTime = 0;
            } else {
                if (Math.abs(headYaw - lastStableHead) > 15.0F) {
                    headStableTime = 0;
                    lastStableHead = headYaw;
                    bodyYaw = Mth.rotateIfNecessary(bodyYaw, headYaw, 75.0F);
                } else {
                    headStableTime++;
                    if (headStableTime > 10) {
                        int elapsed = headStableTime - 10;
                        float frac = Mth.clamp(elapsed / 10.0F, 0.0F, 1.0F);
                        float remaining = 75.0F * (1.0F - frac);
                        bodyYaw = Mth.rotateIfNecessary(bodyYaw, headYaw, remaining);
                    }
                }
            }
            System.out.printf(Locale.ROOT, "body %d %.4f %.4f %d%n", tick, bodyYaw, headYaw, headStableTime);
        }
    }

    // Dispatch mirrors Mob.serverAiStep. The selectors and their callbacks run
    // in the patched Paper classes; no server or Minecraft world is created.
    static void paired(int id) {
        var targets = new GoalSelector();
        var actions = new GoalSelector();
        var hurt = new Probe("hurt", TARGET);
        var player = new Probe("player", TARGET);
        var villager = new Probe("villager", TARGET);
        var golem = new Probe("golem", TARGET);
        var melee = new Probe("melee", MOVE);
        targets.addGoal(1, hurt);
        targets.addGoal(2, player);
        targets.addGoal(3, villager);
        targets.addGoal(3, golem);
        actions.addGoal(2, melee);
        for (int age = 1; age <= 6; age++) {
            hurt.enabled = age == 3 || age == 4;
            player.enabled = age >= 6;
            villager.enabled = age >= 2;
            if ((age + id) % 2 != 0 && age > 1) {
                targets.tickRunningGoals(false);
                actions.tickRunningGoals(false);
            } else {
                targets.tick();
                actions.tick();
            }
            System.out.println(id + "/" + age + " " + String.join(" ", events));
            events.clear();
        }
    }

    static void instances() {
        var selector = new GoalSelector();
        var swell = new Probe("swell", MOVE);
        var avoidOcelot = new Probe("avoid_ocelot", MOVE);
        var avoidCat = new Probe("avoid_cat", MOVE);
        var eat = new Probe("eat", false, MOVE, LOOK);
        var chase = new Probe("chase", MOVE, LOOK);
        var stroll = new Probe("stroll", MOVE);
        selector.addGoal(2, swell);
        selector.addGoal(3, avoidOcelot);
        selector.addGoal(3, avoidCat);
        selector.addGoal(4, eat);
        selector.addGoal(4, chase);
        selector.addGoal(5, stroll);

        for (int step = 1; step <= 5; step++) {
            swell.enabled = step == 2;
            avoidOcelot.enabled = step >= 2 && step <= 4;
            avoidCat.enabled = step >= 2;
            eat.enabled = step <= 2;
            chase.enabled = step >= 2;
            stroll.enabled = true;
            selector.tick();
            System.out.println("active/" + step + " " + String.join(" ", events));
            events.clear();
        }
        for (int inactive = 1; inactive <= 6; inactive++) {
            if (inactive == 3) {
                avoidCat.enabled = false;
            }
            if (selector.inactiveTick()) {
                selector.tick();
            }
            System.out.println("inactive/" + inactive + (events.isEmpty() ? "" : " " + String.join(" ", events)));
            events.clear();
        }
    }

    public static void main(String[] args) {
        if (args.length > 0 && args[0].equals("scans")) {
            // Entity.SHARED_RANDOM uses Moonrise's ThreadUnsafeRandom. Replay
            // interleaved ordinary and iron golem scans with fixed seeds.
            for (long seed : new long[]{0L, -42L, 123456789L}) {
                var random = new ca.spottedleaf.moonrise.common.util.ThreadUnsafeRandom(seed);
                StringBuilder scans = new StringBuilder();
                for (int i = 0; i < 48; i++) {
                    int interval = i % 3 == 2 ? 3 : 5;
                    scans.append(random.nextInt(interval) == 0 ? 'Y' : '-');
                }
                System.out.println(seed + " " + scans);
            }
            return;
        }
        if (args.length > 0 && args[0].equals("paired")) {
            paired(100);
            paired(101);
            return;
        }
        if (args.length > 0 && args[0].equals("instances")) {
            instances();
            return;
        }
        if (args.length > 0 && args[0].equals("controls")) {
            controls();
            return;
        }
        if (args.length > 0 && args[0].equals("navigation")) {
            navigation();
            return;
        }
        var selector = new GoalSelector();
        var stroll = new Probe("stroll", MOVE);
        var tempt = new Probe("tempt", MOVE, LOOK);
        var panic = new Probe("panic", MOVE);
        var look = new Probe("look", LOOK);
        selector.addGoal(8, stroll);
        selector.addGoal(2, tempt);
        selector.addGoal(1, panic);
        selector.addGoal(3, look);
        for (int step = 1; step <= 6; step++) {
            if (step == 3) panic.enabled = false;
            if (step == 4) selector.disableControlFlag(MOVE);
            if (step == 5) selector.enableControlFlag(MOVE);
            if (step == 6) selector.removeGoal(tempt);
            selector.tick();
            System.out.println(String.join(" ", events));
            events.clear();
        }
    }
}
