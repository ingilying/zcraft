// Exports WalkNodeEvaluator's per-state PathType classification from the pinned Paper jar.
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;

import net.minecraft.SharedConstants;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.pathfinder.PathType;
import net.minecraft.world.level.pathfinder.NodeEvaluator;
import net.minecraft.world.level.pathfinder.PathComputationType;
import net.minecraft.world.level.block.BaseRailBlock;
import net.minecraft.world.level.block.BaseFireBlock;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.DoorBlock;
import net.minecraft.world.level.block.FenceGateBlock;
import net.minecraft.world.level.block.FenceBlock;
import net.minecraft.world.level.block.LeavesBlock;
import net.minecraft.world.level.block.SpeleothemBlock;
import net.minecraft.world.level.block.TrapDoorBlock;
import net.minecraft.world.level.block.WallBlock;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.material.Fluids;

public class BlockPathTypeDump {
    private static PathType pathType(BlockState state) {
        if (state.isAir()) return PathType.OPEN;
        if (state.getBlock() instanceof TrapDoorBlock || state.is(Blocks.LILY_PAD) || state.is(Blocks.BIG_DRIPLEAF)) return PathType.TRAPDOOR;
        if (state.is(Blocks.POWDER_SNOW)) return PathType.POWDER_SNOW;
        if (state.is(Blocks.CACTUS) || state.is(Blocks.SWEET_BERRY_BUSH)) return PathType.DAMAGING;
        if (state.is(Blocks.HONEY_BLOCK)) return PathType.STICKY_HONEY;
        if (state.is(Blocks.COCOA)) return PathType.COCOA;
        if (state.is(Blocks.WITHER_ROSE) || state.getBlock() instanceof SpeleothemBlock) return PathType.DAMAGE_CAUTIOUS;
        if (state.getFluidState().getType() == Fluids.LAVA || state.getFluidState().getType() == Fluids.FLOWING_LAVA) return PathType.LAVA;
        if (state.getBlock() instanceof BaseFireBlock || NodeEvaluator.isBurningBlock(state)) return PathType.FIRE;
        Block block = state.getBlock();
        if (block instanceof DoorBlock door) {
            if (state.getValue(DoorBlock.OPEN)) return PathType.DOOR_OPEN;
            return door.type().canOpenByHand() ? PathType.DOOR_WOOD_CLOSED : PathType.DOOR_IRON_CLOSED;
        }
        if (block instanceof BaseRailBlock) return PathType.RAIL;
        if (block instanceof LeavesBlock) return PathType.LEAVES;
        if (block instanceof FenceBlock || block instanceof WallBlock
                || (block instanceof FenceGateBlock && !state.getValue(FenceGateBlock.OPEN))) return PathType.FENCE;
        if (!state.isPathfindable(PathComputationType.LAND)) return PathType.BLOCKED;
        return (state.getFluidState().getType() == Fluids.WATER || state.getFluidState().getType() == Fluids.FLOWING_WATER) ? PathType.WATER : PathType.OPEN;
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        int[] types = new int[Block.BLOCK_STATE_REGISTRY.size()];
        for (Block block : BuiltInRegistries.BLOCK) {
            for (BlockState state : block.getStateDefinition().getPossibleStates()) {
                types[Block.getId(state)] = pathType(state).ordinal();
            }
        }
        StringBuilder out = new StringBuilder(types.length * 3).append('[');
        for (int i = 0; i < types.length; i++) {
            if (i > 0) out.append(',');
            out.append(types[i]);
        }
        out.append("]\n");
        Path path = Path.of(args.length > 0 ? args[0] : "assets/generated/block_path_type.json");
        Files.createDirectories(path.getParent());
        Files.writeString(path, out.toString(), StandardCharsets.UTF_8);
        System.err.println("wrote " + path + " states=" + types.length);
    }
}
