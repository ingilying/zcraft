import java.util.ArrayList;
import java.util.EnumSet;
import java.util.List;
import net.minecraft.world.entity.ai.goal.Goal;
import net.minecraft.world.entity.ai.goal.GoalSelector;
import static net.minecraft.world.entity.ai.goal.Goal.Flag.*;

// Run with the patched paper-server jar first on the class path.
public class AiGoalTrace {
    static final List<String> events = new ArrayList<>();

    static final class Probe extends Goal {
        final String name;
        boolean enabled = true;

        Probe(String name, Flag first, Flag... rest) {
            this.name = name;
            setFlags(EnumSet.of(first, rest));
        }

        public boolean canUse() { events.add("?" + name); return enabled; }
        public boolean canContinueToUse() { events.add("=" + name); return enabled; }
        public void start() { events.add("+" + name); }
        public void stop() { events.add("-" + name); }
        public boolean requiresUpdateEveryTick() { return name.equals("melee"); }
        public void tick() { events.add("*" + name); }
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

    public static void main(String[] args) {
        if (args.length > 0 && args[0].equals("paired")) {
            paired(100);
            paired(101);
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
