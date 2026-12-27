// Dumps Paper's UNOFFSET collision boxes plus per-state OffsetType metadata for every vanilla block state.
// Run with the same Paper classpath as BlockLightDump.java.
// `offsets` entries are [mode, max_horizontal, max_vertical]:
//   0 = no offset, 1 = OffsetType.XZ, 2 = OffsetType.XYZ (matching BlockBehaviour.Properties.offsetType).
// `state_offset` indexes `offsets` per vanilla global BlockState ID.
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
        int[] stateOffset = new int[Block.BLOCK_STATE_REGISTRY.size()];
        LinkedHashMap<String, Integer> ids = new LinkedHashMap<>();
        List<String> shapes = new ArrayList<>();
        LinkedHashMap<String, Integer> offsetIds = new LinkedHashMap<>();
        List<String> offsets = new ArrayList<>();
        offsets.add("[0,0.0,0.0]");
        offsetIds.put("[0,0.0,0.0]", 0);
        for (Block block : BuiltInRegistries.BLOCK) {
            for (BlockState state : block.getStateDefinition().getPossibleStates()) {
                // At (0,0,0) Mth.getSeed is 0, so Paper's offset formula returns
                // (-maxHorizontal, -maxVertical, -maxHorizontal) clamped by max offsets.
                net.minecraft.world.phys.Vec3 offset = state.getOffset(BlockPos.ZERO);
                double ox = offset.x;
                double oy = offset.y;
                double oz = offset.z;
                int mode = oy != 0.0 ? 2 : (ox != 0.0 || oz != 0.0 ? 1 : 0);
                double maxH = mode == 0 ? 0.0 : -ox;
                double maxV = mode == 2 ? -oy : 0.0;
                String offsetKey = "[" + mode + "," + maxH + "," + maxV + "]";
                Integer offsetId = offsetIds.get(offsetKey);
                if (offsetId == null) {
                    offsetId = offsets.size();
                    offsetIds.put(offsetKey, offsetId);
                    offsets.add(offsetKey);
                }
                stateOffset[Block.getId(state)] = offsetId;
                StringBuilder shape = new StringBuilder("[");
                for (AABB box : state.getCollisionShape(EmptyBlockGetter.INSTANCE, BlockPos.ZERO).toAabbs()) {
                    if (shape.length() > 1) shape.append(',');
                    shape.append('[').append(box.minX - ox).append(',').append(box.minY - oy).append(',').append(box.minZ - oz)
                        .append(',').append(box.maxX - ox).append(',').append(box.maxY - oy).append(',').append(box.maxZ - oz).append(']');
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
        out.append("],\"offsets\":[");
        for (int i = 0; i < offsets.size(); i++) {
            if (i > 0) out.append(',');
            out.append(offsets.get(i));
        }
        out.append("],\"state_offset\":[");
        for (int i = 0; i < stateOffset.length; i++) {
            if (i > 0) out.append(',');
            out.append(stateOffset[i]);
        }
        out.append("]}\n");
        Path path = Path.of(args.length > 0 ? args[0] : "assets/generated/block_collision.json");
        Files.createDirectories(path.getParent());
        Files.writeString(path, out.toString(), StandardCharsets.UTF_8);
        System.err.println("wrote " + path + " states=" + stateShape.length + " unique_shapes=" + shapes.size() + " unique_offsets=" + offsets.size());
    }
}
