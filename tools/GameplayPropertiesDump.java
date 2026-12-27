// Dumps per-item gameplay defaults and per-block-state mining properties of Paper 26.3
// into `assets/generated/gameplay_properties.json`.
//
// Usage (from repo root):
//   CP="Paper/paper-server/build/tmp/macheRemapJar/unsigned-server.jar:$(find ~/.gradle/caches/modules-2 -name '*.jar' | tr '\n' ':')"
//   javac -nowarn -cp "$CP" -d /tmp/gameplayprops tools/GameplayPropertiesDump.java
//   java -cp "/tmp/gameplayprops:$CP" GameplayPropertiesDump assets/generated/gameplay_properties.json

import com.mojang.datafixers.util.Either;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderSet;
import net.minecraft.core.component.DataComponents;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.component.Consumable;
import net.minecraft.world.item.component.CookingFuel;
import net.minecraft.world.food.FoodProperties;
import net.minecraft.world.item.component.ItemAttributeModifiers;
import net.minecraft.world.item.component.Tool;
import net.minecraft.world.item.component.UseCooldown;
import net.minecraft.world.item.equipment.Equippable;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.storage.loot.providers.number.ints.ResolvableInt;

public class GameplayPropertiesDump {
    static void bootstrap() {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        net.minecraft.core.HolderLookup.Provider registryAccess =
            net.minecraft.data.registries.VanillaRegistries.createReloadableLookup(
                net.minecraft.data.registries.VanillaRegistries.createWorldLookup());
        net.minecraft.core.HolderLookup.Provider lookup = (net.minecraft.core.HolderLookup.Provider)
            java.lang.reflect.Proxy.newProxyInstance(
                GameplayPropertiesDump.class.getClassLoader(),
                new Class<?>[] {net.minecraft.core.HolderLookup.Provider.class},
                (proxy, method, margs) -> {
                    if (method.getName().equals("getOrThrow") && margs != null && margs.length == 1
                            && margs[0] instanceof net.minecraft.tags.TagKey<?> tag) {
                        return net.minecraft.core.HolderSet.emptyNamed(new net.minecraft.core.HolderOwner() {}, (net.minecraft.tags.TagKey) tag);
                    }
                    if (method.getName().equals("lookupOrThrow") && margs != null && margs.length == 1) {
                        var original = registryAccess.lookupOrThrow((net.minecraft.resources.ResourceKey<? extends net.minecraft.core.Registry<?>>) margs[0]);
                        return java.lang.reflect.Proxy.newProxyInstance(
                            GameplayPropertiesDump.class.getClassLoader(),
                            new Class<?>[] {net.minecraft.core.HolderLookup.RegistryLookup.class},
                            (p2, m2, a2) -> {
                                if (m2.getName().equals("getOrThrow") && a2 != null && a2.length == 1
                                        && a2[0] instanceof net.minecraft.tags.TagKey<?> tag) {
                                    return net.minecraft.core.HolderSet.emptyNamed(new net.minecraft.core.HolderOwner() {}, (net.minecraft.tags.TagKey) tag);
                                }
                                if (m2.getName().equals("get") && a2 != null && a2.length == 1
                                        && a2[0] instanceof net.minecraft.tags.TagKey<?>) {
                                    return java.util.Optional.empty();
                                }
                                try {
                                    return m2.invoke(original, a2);
                                } catch (java.lang.reflect.InvocationTargetException e) {
                                    throw e.getCause();
                                }
                            });
                    }
                    try {
                        return method.invoke(registryAccess, margs);
                    } catch (java.lang.reflect.InvocationTargetException e) {
                        throw e.getCause();
                    }
                });
        for (var pending : BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(lookup)) {
            pending.apply();
        }
    }

    public static void main(String[] args) throws IOException {
        bootstrap();
        StringBuilder sb = new StringBuilder();
        sb.append("{\n");

        appendRegistry(sb, "data_component_types", BuiltInRegistries.DATA_COMPONENT_TYPE);
        appendRegistry(sb, "menus", BuiltInRegistries.MENU);
        appendRegistry(sb, "block_entity_types", BuiltInRegistries.BLOCK_ENTITY_TYPE);
        appendRegistry(sb, "mob_effects", BuiltInRegistries.MOB_EFFECT);
        appendRegistry(sb, "sound_events", BuiltInRegistries.SOUND_EVENT);
        appendRegistry(sb, "potions", BuiltInRegistries.POTION);
        appendRegistry(sb, "particle_types", BuiltInRegistries.PARTICLE_TYPE);

        int itemCount = BuiltInRegistries.ITEM.size();
        sb.append("  \"items\": [\n");
        for (int id = 0; id < itemCount; id++) {
            Item item = BuiltInRegistries.ITEM.byId(id);
            ItemStack stack = new ItemStack(item);
            int maxStack = item.getDefaultMaxStackSize();
            int maxDamage = stack.getOrDefault(DataComponents.MAX_DAMAGE, 0);
            int fuel = fuelTicks(stack);
            ItemAttributeModifiers mods = stack.getOrDefault(DataComponents.ATTRIBUTE_MODIFIERS, ItemAttributeModifiers.EMPTY);
            double attackDamage = mods.compute(Attributes.ATTACK_DAMAGE, 1.0, EquipmentSlot.MAINHAND);
            double attackSpeed = mods.compute(Attributes.ATTACK_SPEED, Attributes.ATTACK_SPEED.value().getDefaultValue(), EquipmentSlot.MAINHAND);
            double armor = 0.0;
            double toughness = 0.0;
            for (EquipmentSlot slot : new EquipmentSlot[] {EquipmentSlot.HEAD, EquipmentSlot.CHEST, EquipmentSlot.LEGS, EquipmentSlot.FEET}) {
                armor = Math.max(armor, mods.compute(Attributes.ARMOR, Attributes.ARMOR.value().getDefaultValue(), slot));
                toughness = Math.max(toughness, mods.compute(Attributes.ARMOR_TOUGHNESS, Attributes.ARMOR_TOUGHNESS.value().getDefaultValue(), slot));
            }
            Equippable equippable = stack.get(DataComponents.EQUIPPABLE);
            int equipSlot = equippable == null ? 255 : equipmentSlotIndex(equippable.slot());
            FoodProperties food = stack.get(DataComponents.FOOD);
            Consumable consumable = stack.get(DataComponents.CONSUMABLE);
            int nutrition = food == null ? 0 : food.nutrition();
            double saturation = food == null ? 0.0 : food.saturation();
            int eatTicks = consumable == null ? 0 : Math.round(consumable.consumeSeconds() * 20.0F);
            UseCooldown useCooldown = stack.get(DataComponents.USE_COOLDOWN);
            int useCooldownTicks = useCooldown == null ? 0 : useCooldown.ticks();
            float minimumAttackCharge = stack.getOrDefault(DataComponents.MINIMUM_ATTACK_CHARGE, 0.0F);

            sb.append("    {\"max_stack\":").append(maxStack)
                .append(",\"max_damage\":").append(maxDamage)
                .append(",\"fuel\":").append(fuel)
                .append(",\"attack_damage\":").append(fmt(attackDamage))
                .append(",\"attack_speed\":").append(fmt(attackSpeed))
                .append(",\"armor\":").append(fmt(armor))
                .append(",\"toughness\":").append(fmt(toughness))
                .append(",\"equip_slot\":").append(equipSlot)
                .append(",\"nutrition\":").append(nutrition)
                .append(",\"saturation\":").append(fmt(saturation))
                .append(",\"eat_ticks\":").append(eatTicks)
                .append(",\"use_cooldown_ticks\":").append(useCooldownTicks)
                .append(",\"cooldown_group\":");
            if (useCooldown != null && useCooldown.cooldownGroup().isPresent()) {
                sb.append('"').append(escape(useCooldown.cooldownGroup().get().toString())).append('"');
            } else {
                sb.append("null");
            }
            sb.append(",\"minimum_attack_charge\":").append(fmt(minimumAttackCharge))
                .append(",\"tool\":");
            Tool tool = stack.get(DataComponents.TOOL);
            if (tool == null) {
                sb.append("null");
            } else {
                sb.append("{\"default_speed\":").append(fmt(tool.defaultMiningSpeed()))
                    .append(",\"damage_per_block\":").append(tool.damagePerBlock())
                    .append(",\"rules\":[");
                List<Tool.Rule> rules = tool.rules();
                for (int r = 0; r < rules.size(); r++) {
                    if (r > 0) sb.append(',');
                    Tool.Rule rule = rules.get(r);
                    sb.append("{\"blocks\":[");
                    List<String> names = new ArrayList<>();
                    HolderSet<Block> set = rule.blocks();
                    Either<net.minecraft.tags.TagKey<Block>, List<Holder<Block>>> unwrap = set.unwrap();
                    if (unwrap.left().isPresent()) {
                        names.add("#" + unwrap.left().get().location());
                    } else {
                        for (Holder<Block> holder : unwrap.right().orElseThrow()) {
                            names.add(BuiltInRegistries.BLOCK.getKey(holder.value()).toString());
                        }
                    }
                    for (int i = 0; i < names.size(); i++) {
                        if (i > 0) sb.append(',');
                        sb.append('"').append(escape(names.get(i))).append('"');
                    }
                    sb.append("],\"speed\":");
                    if (rule.speed().isPresent()) sb.append(fmt(rule.speed().get())); else sb.append("null");
                    sb.append(",\"correct\":");
                    if (rule.correctForDrops().isPresent()) sb.append(rule.correctForDrops().get()); else sb.append("null");
                    sb.append('}');
                }
                sb.append("]}");
            }
            sb.append('}');
            if (id + 1 < itemCount) sb.append(',');
            sb.append('\n');
        }
        sb.append("  ],\n");

        int totalStates = Block.BLOCK_STATE_REGISTRY.size();
        float[] destroySpeed = new float[totalStates];
        boolean[] requiresTool = new boolean[totalStates];
        for (Block block : BuiltInRegistries.BLOCK) {
            for (BlockState state : block.getStateDefinition().getPossibleStates()) {
                int id = Block.getId(state);
                if (id >= 0 && id < totalStates) {
                    destroySpeed[id] = state.getDestroySpeed(null, net.minecraft.core.BlockPos.ZERO);
                    requiresTool[id] = state.requiresCorrectToolForDrops();
                }
            }
        }
        sb.append("  \"total_block_states\": ").append(totalStates).append(",\n");
        sb.append("  \"destroy_speed\": [");
        for (int i = 0; i < totalStates; i++) {
            if (i > 0) sb.append(',');
            sb.append(fmt(destroySpeed[i]));
        }
        sb.append("],\n  \"requires_correct_tool\": [");
        for (int i = 0; i < totalStates; i++) {
            if (i > 0) sb.append(',');
            sb.append(requiresTool[i] ? 1 : 0);
        }
        sb.append("]\n}\n");

        Path out = Path.of(args.length > 0 ? args[0] : "assets/generated/gameplay_properties.json");
        Files.createDirectories(out.getParent());
        Files.writeString(out, sb.toString(), StandardCharsets.UTF_8);
        System.err.println("wrote " + out + " items=" + itemCount + " states=" + totalStates);
    }

    private static int equipmentSlotIndex(EquipmentSlot slot) {
        return switch (slot) {
            case MAINHAND -> 0;
            case OFFHAND -> 1;
            case FEET -> 2;
            case LEGS -> 3;
            case CHEST -> 4;
            case HEAD -> 5;
            default -> 255;
        };
    }

    private static int fuelTicks(ItemStack stack) {
        CookingFuel fuel = stack.get(DataComponents.COOKING_FUEL);
        if (fuel == null) return 0;
        ResolvableInt burn = fuel.burnTime();
        if (burn instanceof ResolvableInt.Constant c) return Math.max(0, c.value());
        if (burn instanceof ResolvableInt.Reference r) return providerBurnTime(r.key());
        return 0;
    }

    // Values defined by ContextIntProviders.bootstrap() in the vanilla 26.3 data pack.
    private static int providerBurnTime(ResourceKey<?> key) {
        String path = key.identifier().getPath();
        return switch (path) {
            case "cooking/time_bamboo" -> 50;
            case "cooking/time_wool_slabs" -> 50;
            case "cooking/time_wool_carpets" -> 67;
            case "cooking/time_dry_plants" -> 100;
            case "cooking/time_wood_items_extra_small" -> 100;
            case "cooking/time_wool" -> 100;
            case "cooking/time_wood_slabs" -> 150;
            case "cooking/time_wood_items_large" -> 200;
            case "cooking/time_roots" -> 300;
            case "cooking/time_wood_blocks" -> 300;
            case "cooking/time_wood_items_small" -> 300;
            case "cooking/time_hanging_signs" -> 800;
            case "cooking/time_boats" -> 1200;
            case "cooking/time_coal" -> 1600;
            case "cooking/time_blaze_rod" -> 2400;
            case "cooking/time_dried_kelp_block" -> 4001;
            case "cooking/time_coal_block" -> 16000;
            case "cooking/time_lava_bucket" -> 20000;
            default -> 0;
        };
    }

    private static void appendRegistry(StringBuilder sb, String name, net.minecraft.core.Registry<?> registry) {
        sb.append("  \"").append(name).append("\": [");
        for (int id = 0; id < registry.size(); id++) {
            if (id > 0) sb.append(',');
            Object value = ((net.minecraft.core.Registry) registry).byId(id);
            sb.append('"').append(escape(((net.minecraft.core.Registry) registry).getKey(value).toString())).append('"');
        }
        sb.append("],\n");
    }

    private static String fmt(double v) {
        if (Double.isNaN(v) || Double.isInfinite(v)) return "0.0";
        if (v == Math.rint(v)) return String.format(java.util.Locale.ROOT, "%.1f", v);
        return String.format(java.util.Locale.ROOT, "%.6g", v);
    }

    private static String escape(String s) {
        return s.replace("\\", "\\\\").replace("\"", "\\\"");
    }
}
