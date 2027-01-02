import java.util.ArrayList;
import java.util.List;
import org.bukkit.command.Command;
import org.bukkit.command.CommandSender;
import org.bukkit.entity.Fireball;
import org.bukkit.entity.LivingEntity;
import org.bukkit.entity.Mob;
import org.bukkit.event.EventHandler;
import org.bukkit.event.Listener;
import org.bukkit.event.entity.ProjectileLaunchEvent;
import org.bukkit.plugin.java.JavaPlugin;

// Fix the victims in a frozen world and record actual launches, before projectile travel.
public final class PaperFireProbe extends JavaPlugin implements Listener {
    private final List<String> launches = new ArrayList<>();
    @Override public void onEnable() {
        getServer().getPluginManager().registerEvents(this, this);
    }
    @EventHandler public void onLaunch(ProjectileLaunchEvent event) {
        if (event.getEntity() instanceof Fireball ball && ball.getShooter() instanceof Mob mob
                && mob.getScoreboardTags().contains("probe")) {
            launches.add(mob.getType().getKey().getKey() + " " + mob.getTicksLived());
            event.setCancelled(true);
        }
    }
    @Override public boolean onCommand(CommandSender sender, Command command, String label, String[] args) {
        if (args.length == 0) {
            launches.forEach(line -> getLogger().info("LAUNCH " + line));
            return true;
        }
        var entities = getServer().getWorlds().getFirst().getEntities();
        for (var entity : entities) {
            if (!(entity instanceof Mob mob) || !mob.getScoreboardTags().contains("probe")) continue;
            for (var candidate : entities) {
                if (candidate instanceof LivingEntity victim && victim.getScoreboardTags().contains("victim")
                        && victim.getLocation().distanceSquared(mob.getLocation()) < 400) {
                    mob.setTarget(victim);
                }
            }
        }
        return true;
    }
}
