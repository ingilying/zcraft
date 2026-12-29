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

public class AiFollowRanges {
    @SuppressWarnings("unchecked")
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var rows = new TreeMap<String, Double>();
        for (var type : BuiltInRegistries.ENTITY_TYPE) {
            if (!DefaultAttributes.hasSupplier(type)) continue;
            var attrs = DefaultAttributes.getSupplier((EntityType<? extends LivingEntity>) type);
            if (attrs.hasAttribute(Attributes.FOLLOW_RANGE)) {
                rows.put(BuiltInRegistries.ENTITY_TYPE.getKey(type).toString(),
                        attrs.getBaseValue(Attributes.FOLLOW_RANGE));
            }
        }
        var output = new StringBuilder();
        rows.forEach((id, value) -> output.append(id).append(" ").append(value).append("\n"));
        Files.writeString(Path.of(args[0]), output);
    }
}
