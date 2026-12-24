// Dumps Paper's context-free collision boxes for every vanilla block state.
// Run with the same Paper classpath as BlockLightDump.java.
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;

import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.EmptyBlockGetter;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.phys.AABB;

public class BlockCollisionDump {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        int[] stateShape = new int[Block.BLOCK_STATE_REGISTRY.size()];
        LinkedHashMap<String, Integer> ids = new LinkedHashMap<>();
        List<String> shapes = new ArrayList<>();
        for (Block block : BuiltInRegistries.BLOCK) {
            for (BlockState state : block.getStateDefinition().getPossibleStates()) {
                StringBuilder shape = new StringBuilder("[");
                for (AABB box : state.getCollisionShape(EmptyBlockGetter.INSTANCE, BlockPos.ZERO).toAabbs()) {
                    if (shape.length() > 1) shape.append(',');
                    shape.append('[').append(box.minX).append(',').append(box.minY).append(',').append(box.minZ)
                        .append(',').append(box.maxX).append(',').append(box.maxY).append(',').append(box.maxZ).append(']');
                }
                shape.append(']');
                String key = shape.toString();
                Integer id = ids.get(key);
                if (id == null) {
                    id = shapes.size();
                    ids.put(key, id);
                    shapes.add(key);
                }
                stateShape[Block.getId(state)] = id;
            }
        }
        StringBuilder out = new StringBuilder("{\"shapes\":[");
        for (int i = 0; i < shapes.size(); i++) {
            if (i > 0) out.append(',');
            out.append(shapes.get(i));
        }
        out.append("],\"state_shape\":[");
        for (int i = 0; i < stateShape.length; i++) {
            if (i > 0) out.append(',');
            out.append(stateShape[i]);
        }
        out.append("]}\n");
        Path path = Path.of(args.length > 0 ? args[0] : "assets/generated/block_collision.json");
        Files.createDirectories(path.getParent());
        Files.writeString(path, out.toString(), StandardCharsets.UTF_8);
        System.err.println("wrote " + path + " states=" + stateShape.length + " unique_shapes=" + shapes.size());
    }
}
