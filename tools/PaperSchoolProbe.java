import io.papermc.paper.entity.SchoolableFish;
import java.util.HashSet;
import org.bukkit.command.Command;
import org.bukkit.command.CommandSender;
import org.bukkit.plugin.java.JavaPlugin;

// Loaded only in the disposable AI test world. School links are not stored in NBT.
public final class PaperSchoolProbe extends JavaPlugin {
    @Override public boolean onCommand(CommandSender sender, Command command, String label, String[] args) {
        var leaders = new HashSet<SchoolableFish>();
        for (var entity : getServer().getWorlds().getFirst().getEntities()) {
            if (!(entity instanceof SchoolableFish fish) || !fish.getScoreboardTags().contains("probe")) continue;
            var leader = fish.getSchoolLeader();
            if (leader != null) leaders.add(leader);
            getLogger().info("SCHOOL " + fish.getType().getKey().getKey() + " " +
                fish.getMaxSchoolSize() + " " + fish.getSchoolSize() + " " + (leader != null ? 1 : 0));
        }
        if (args.length == 1 && args[0].equals("remove")) leaders.forEach(fish -> fish.remove());
        return true;
    }
}
