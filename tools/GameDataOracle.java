// Runtime block-state and item-remainder facts absent from vanilla reports.
// Uses unobfuscated official Minecraft Java 26.3 classes directly.
import java.io.PrintStream;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.ItemStackTemplate;
import net.minecraft.world.level.EmptyBlockGetter;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.state.BlockState;

class GameDataOracle {
    public static void main(String[] args) {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        PrintStream output = Bootstrap.STDOUT;
        for (BlockState state : Block.BLOCK_STATE_REGISTRY) {
            int id = Block.BLOCK_STATE_REGISTRY.getId(state);
            Block block = state.getBlock();
            var blockName = BuiltInRegistries.BLOCK.getKey(block);
            var itemName = BuiltInRegistries.ITEM.getKey(block.asItem());
            boolean collision = !state.getCollisionShape(EmptyBlockGetter.INSTANCE, BlockPos.ZERO).isEmpty();
            boolean skylight = state.propagatesSkylightDown();
            int lightEmission = state.getLightEmission();
            int lightBlock = state.getLightDampening();
            output.println(id + "\t" + blockName + "\t"
                    + state.getDestroySpeed(EmptyBlockGetter.INSTANCE, BlockPos.ZERO) + "\t"
                    + state.requiresCorrectToolForDrops() + "\t" + state.isAir() + "\t"
                    + state.liquid() + "\t" + state.canOcclude() + "\t"
                    + state.canBeReplaced() + "\t" + collision + "\t" + skylight + "\t"
                    + lightEmission + "\t" + lightBlock + "\t" + itemName);
        }
        for (Item item : BuiltInRegistries.ITEM) {
            ItemStackTemplate remainder = item.getCraftingRemainder();
            if (remainder != null) {
                var src = BuiltInRegistries.ITEM.getKey(item);
                var dst = BuiltInRegistries.ITEM.getKey(remainder.item().value());
                output.println("REMAINDER\t" + src + "\t" + dst);
            }
        }
    }
}
