// Temporary test plugin, loaded only in the isolated world created by paper_light_parity.py.
import java.io.DataInputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import net.minecraft.core.BlockPos;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.block.Block;
import org.bukkit.Bukkit;
import org.bukkit.craftbukkit.CraftWorld;
import org.bukkit.plugin.java.JavaPlugin;

public final class PaperLightProbe extends JavaPlugin {
    private DataInputStream input;
    private ServerLevel level;
    private int frames;
    private int step;

    @Override public void onEnable() {
        Bukkit.getScheduler().runTask(this, () -> {
            try {
                input = new DataInputStream(Files.newInputStream(Path.of("frames.bin")));
                frames = input.readInt();
                var world = (CraftWorld) Bukkit.getWorlds().getFirst();
                level = world.getHandle();
                for (int z = -1; z <= 0; z++) for (int x = -1; x <= 0; x++)
                    world.setChunkForceLoaded(x, z, true);
                advance();
            } catch (Throwable t) {
                fail(t);
            }
        });
    }

    private void advance() throws Exception {
        int count = input.readInt();
        for (int i = 0; i < count; i++) {
            var p = new BlockPos(input.readInt(), input.readInt(), input.readInt());
            var state = Block.stateById(input.readInt());
            if (level.getBlockState(p) != state) level.setBlock(p, state, 2, 512);
        }
        // Let the real server process pending Starlight tasks between edits.
        Bukkit.getScheduler().runTaskLater(this, () -> {
            try {
                for (int z = -1; z <= 0; z++) for (int x = -1; x <= 0; x++) {
                    ChunkPacketCheck.read(input, step, new ChunkPos(x,z), level.getChunk(x,z),
                        level.registryAccess(), level.getLightEngine());
                }
                if (++step < frames) {
                    advance();
                } else {
                    if (input.read() != -1) throw new AssertionError("trailing fixture data");
                    input.close();
                    getLogger().info("ZCRAFT_LIGHT_OK " + step);
                }
            } catch (Throwable t) {
                fail(t);
            }
        }, 10L);
    }

    private void fail(Throwable t) {
        t.printStackTrace();
        getLogger().severe("ZCRAFT_LIGHT_FAILED " + t);
    }
}
