// Dumps per-`BlockState` light properties of the local Paper (Mojang-mapped) server jar into
// `assets/generated/block_light.json`, indexed by vanilla global `BlockState` ID (`Block.getId`).
//
// Usage (from the repo root, after `./gradlew :paper-server:...` produced the remapped jar):
//   CP="Paper/paper-server/build/tmp/macheRemapJar/unsigned-server.jar:$(find ~/.gradle/caches/modules-2 -name '*.jar' | tr '\n' ':')"
//   javac -nowarn -cp "$CP" -d /tmp/blocklight tools/BlockLightDump.java
//   java -cp "/tmp/blocklight:$CP" BlockLightDump assets/generated/block_light.json
//
// Columns: `emission` = `BlockState.getLightEmission()` (0..15), `dampening` = `getLightDampening()`
// (light opacity, 15 = fully opaque), `solid` = `canOcclude() && !useShapeForLightOcclusion()`
// (approximates Paper Anti-Xray's `isRedstoneConductor` "solid neighbour" test),
// `top_full` = `Block.isFaceFull(state.getCollisionShape(EmptyBlockGetter, ZERO), Direction.UP)`
// (vanilla `PlayerSpawnFinder.getLevelRespawnPos` floor test), `solid_render` = `isSolidRender()`
// (worldgen `PlaceOnGroundDecorator`), `redstone_conductor` = `isRedstoneConductor(EmptyBlockGetter, ZERO)`,
// `replaceable` = `canBeReplaced()`, `face_sturdy_up` =
// `isFaceSturdy(EmptyBlockGetter, ZERO, UP)` (`SupportType.FULL`, worldgen fallen logs / saplings).

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;

import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.EmptyBlockGetter;
import net.minecraft.world.level.pathfinder.PathComputationType;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.phys.shapes.VoxelShape;

public class BlockLightDump {
    public static void main(String[] args) throws IOException {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();

        int total = Block.BLOCK_STATE_REGISTRY.size();
        int[] emission = new int[total];
        int[] dampening = new int[total];
        int[] solid = new int[total];
        int[] topFull = new int[total];
        int[] redstoneConductor = new int[total];
        int[] solidRender = new int[total];
        int[] replaceable = new int[total];
        int[] faceSturdyUp = new int[total];
        int[] pathfindableLand = new int[total];
        int[] collisionNonempty = new int[total];

        int maxId = -1;
        for (Block block : BuiltInRegistries.BLOCK) {
            for (BlockState state : block.getStateDefinition().getPossibleStates()) {
                int id = Block.getId(state);
                maxId = Math.max(maxId, id);
                emission[id] = state.getLightEmission();
                dampening[id] = state.getLightDampening();
                solid[id] = (state.canOcclude() && !state.useShapeForLightOcclusion()) ? 1 : 0;
                VoxelShape shape = state.getCollisionShape(EmptyBlockGetter.INSTANCE, BlockPos.ZERO);
                pathfindableLand[id] = state.isPathfindable(PathComputationType.LAND) ? 1 : 0;
                collisionNonempty[id] = shape.isEmpty() ? 0 : 1;
                topFull[id] = Block.isFaceFull(shape, Direction.UP) ? 1 : 0;
                redstoneConductor[id] = state.isRedstoneConductor(EmptyBlockGetter.INSTANCE, BlockPos.ZERO) ? 1 : 0;
                solidRender[id] = state.isSolidRender() ? 1 : 0;
                replaceable[id] = state.canBeReplaced() ? 1 : 0;
                faceSturdyUp[id] = state.isFaceSturdy(EmptyBlockGetter.INSTANCE, BlockPos.ZERO, Direction.UP) ? 1 : 0;
            }
        }

        StringBuilder sb = new StringBuilder();
        sb.append("{\n  \"total_block_states\": ").append(total).append(",\n");
        appendArray(sb, "emission", emission);
        appendArray(sb, "dampening", dampening);
        appendArray(sb, "solid", solid);
        appendArray(sb, "top_full", topFull);
        appendArray(sb, "redstone_conductor", redstoneConductor);
        appendArray(sb, "solid_render", solidRender);
        appendArray(sb, "replaceable", replaceable);
        appendArray(sb, "face_sturdy_up", faceSturdyUp);
        appendArray(sb, "pathfindable_land", pathfindableLand);
        appendArray(sb, "collision_nonempty", collisionNonempty);
        sb.setLength(sb.length() - 2); // drop the trailing ",\n"
        sb.append("\n}\n");

        Path out = Path.of(args.length > 0 ? args[0] : "assets/generated/block_light.json");
        Files.createDirectories(out.getParent());
        Files.writeString(out, sb.toString(), StandardCharsets.UTF_8);
        System.err.println("wrote " + out + " states=" + total + " max_id=" + maxId);
    }

    private static void appendArray(StringBuilder sb, String name, int[] values) {
        sb.append("  \"").append(name).append("\": [");
        for (int i = 0; i < values.length; i++) {
            if (i > 0) {
                sb.append(',');
            }
            sb.append(values[i]);
        }
        sb.append("],\n");
    }
}
