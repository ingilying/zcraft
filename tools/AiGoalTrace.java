import java.util.ArrayList;
import java.util.EnumSet;
import java.util.List;
import java.util.Locale;
import net.minecraft.util.Mth;
import net.minecraft.world.entity.Mob;
import net.minecraft.world.entity.ai.control.Control;
import net.minecraft.world.entity.ai.control.MoveControl;
import net.minecraft.world.entity.ai.goal.Goal;
import net.minecraft.world.entity.ai.goal.GoalSelector;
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
