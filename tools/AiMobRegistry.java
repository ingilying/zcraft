import java.nio.file.Files;
import java.nio.file.Path;
import java.util.TreeMap;
import net.minecraft.SharedConstants;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.entity.ai.attributes.DefaultAttributes;

public class AiMobRegistry {
    @SuppressWarnings("unchecked")
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var rows = new TreeMap<String, String>();
        for (var type : BuiltInRegistries.ENTITY_TYPE) {
            if (!DefaultAttributes.hasSupplier(type)) continue;
            var attrs = DefaultAttributes.getSupplier((EntityType<? extends LivingEntity>) type);
            if (!attrs.hasAttribute(Attributes.FOLLOW_RANGE)) continue;
            String id = BuiltInRegistries.ENTITY_TYPE.getKey(type).toString();
            var dims = type.getDimensions();
            var spawn = type.getSpawnAABB(0.0, 0.0, 0.0);
            double damage = attrs.hasAttribute(Attributes.ATTACK_DAMAGE)
                ? attrs.getBaseValue(Attributes.ATTACK_DAMAGE)
                : 0.0;
            String row = String.join(
                "\t",
                id,
                type.getCategory().getName(),
                Float.toString(dims.width()),
                Float.toString(dims.height()),
                Float.toString(dims.eyeHeight()),
                Double.toString(spawn.getXsize()),
                Double.toString(spawn.getYsize()),
                Integer.toString(type.clientTrackingRange()),
                Boolean.toString(type.fireImmune()),
                Boolean.toString(type.isAllowedInPeaceful()),
                Double.toString(attrs.getBaseValue(Attributes.MAX_HEALTH)),
                Double.toString(attrs.getBaseValue(Attributes.MOVEMENT_SPEED)),
                Double.toString(damage),
                Double.toString(attrs.getBaseValue(Attributes.FOLLOW_RANGE)),
                Double.toString(attrs.getBaseValue(Attributes.KNOCKBACK_RESISTANCE))
            );
            rows.put(id, row);
        }
        var output = new StringBuilder();
        rows.values().forEach(row -> output.append(row).append("\n"));
        Files.writeString(Path.of(args[0]), output);
    }
}
