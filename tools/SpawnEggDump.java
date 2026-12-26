// Run against the local Paper 26.3 remapped server and its runtime jars.
// java -cp ... SpawnEggDump src/entity/spawn_eggs.in
import java.nio.file.Files;
import java.nio.file.Path;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.entity.ai.attributes.DefaultAttributes;
import net.minecraft.world.item.SpawnEggItem;

public class SpawnEggDump {
    @SuppressWarnings("unchecked")
    public static void main(String[] args) throws Exception {
        GameplayPropertiesDump.bootstrap();
        var out = new StringBuilder("// Generated with tools/SpawnEggDump.java from MC 26.3.\n&[\n");
        for (var item : BuiltInRegistries.ITEM) {
            if (!(item instanceof SpawnEggItem)) continue;
            var type = (EntityType<? extends LivingEntity>) SpawnEggItem.getType(item.getDefaultInstance());
            var attrs = DefaultAttributes.getSupplier(type);
            var category = switch (type.getCategory()) {
                case MONSTER -> "Monster";
                case WATER_AMBIENT, WATER_CREATURE, AXOLOTLS -> "WaterCreature";
                case UNDERGROUND_WATER_CREATURE -> "UndergroundWaterCreature";
                case AMBIENT -> "Ambient";
                default -> "Creature";
            };
            double damage = attrs.hasAttribute(Attributes.ATTACK_DAMAGE) ? attrs.getValue(Attributes.ATTACK_DAMAGE) : 0;
            out.append("    egg!(\"").append(BuiltInRegistries.ITEM.getKey(item)).append("\", \"")
                .append(BuiltInRegistries.ENTITY_TYPE.getKey(type)).append("\", ").append(category)
                .append(", ").append(type.getWidth()).append(", ").append(type.getHeight())
                .append(", ").append(attrs.getValue(Attributes.MAX_HEALTH)).append(", ").append(damage).append("),\n");
        }
        Files.writeString(Path.of(args[0]), out.append("]\n"));
    }
}
