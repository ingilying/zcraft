// Bidirectional Anvil `.mca` interoperability check against vanilla MC 26.3 classes.
//
//   RegionInterop write  <regionFile> <chunkX> <chunkZ> <x,y,z,blockId>...
//       Writes one chunk through vanilla `RegionFile` + `NbtIo` (vanilla sector layout,
//       compression and NBT encoding) with the given blocks placed at world positions
//       (default block states). Prints `MCA_WRITE_OK`.
//
//   RegionInterop verify <regionFile> <chunkX> <chunkZ> <x,y,z,blockId>...
//       Reads the chunk through vanilla `RegionFile` + `NbtIo` and decodes every section's
//       `block_states` / `biomes` with vanilla's palette codecs, asserting the given blocks.
//       Prints `MCA_VERIFY_OK`.
//
//   RegionInterop entities <regionFile> <chunkX> <chunkZ>
//       Reads every entity of the chunk's `entities` list the way vanilla's entity loader
//       starts to: `EntityType.by(ValueInput)` plus the `Pos` / `Motion` / `Rotation` /
//       `UUID` / `Health` codecs and the item stack fields. Prints `ENTITIES_OK <count>`.
//
//   RegionInterop writeentities <regionFile> <chunkX> <chunkZ> <spec>...
//       Writes a chunk whose `entities` list holds vanilla-encoded entity tags built with
//       `TagValueOutput`. Spec: `<entityId>|<x>|<y>|<z>|<itemId>|<count>|<damage>|<name>`
//       (item fields empty for non-item entities). Prints `MCA_WRITE_OK`.
//
// Compile/run like tools/vanilla-client-test/VanillaHeadlessClient.java (same classpath).

import com.mojang.serialization.Codec;
import java.io.DataInputStream;
import java.nio.file.Path;
import java.io.DataOutputStream;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

import net.minecraft.SharedConstants;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.ListTag;
import net.minecraft.nbt.NbtAccounter;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.NbtOps;
import net.minecraft.nbt.NbtUtils;
import net.minecraft.nbt.StringTag;
import net.minecraft.nbt.Tag;
import net.minecraft.core.RegistryAccess;
import net.minecraft.network.chat.Component;
import net.minecraft.network.chat.ComponentSerialization;
import net.minecraft.util.ProblemReporter;
import net.minecraft.world.entity.EntityType;
import java.io.File;
import java.util.stream.Stream;
import net.minecraft.world.item.Item;
import net.minecraft.world.level.storage.TagValueInput;
import net.minecraft.world.level.storage.TagValueOutput;
import net.minecraft.world.level.storage.ValueInput;
import net.minecraft.world.level.storage.ValueOutput;
import net.minecraft.world.phys.Vec2;
import net.minecraft.world.phys.Vec3;
import net.minecraft.core.UUIDUtil;
import java.util.Optional;
import java.util.UUID;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.PalettedContainer;
import net.minecraft.world.level.chunk.PalettedContainerFactory;
import net.minecraft.world.level.chunk.Strategy;
import net.minecraft.world.level.chunk.storage.RegionFile;
import net.minecraft.world.level.chunk.storage.RegionStorageInfo;

public final class RegionInterop {
    @SuppressWarnings({"unchecked", "rawtypes"})
    private static BlockState withProperty(
        BlockState state,
        net.minecraft.world.level.block.state.properties.Property<?> property,
        Comparable<?> value
    ) {
        return state.setValue((net.minecraft.world.level.block.state.properties.Property) property, (Comparable) value);
    }

    private static final int MIN_Y = -64;
    private static final int HEIGHT = 384;
    private static final String BIOME = "minecraft:plains";

    private record BlockSpec(int x, int y, int z, String blockId, String[] properties) {
        @SuppressWarnings("unchecked")
        BlockState state() {
            Block block = BuiltInRegistries.BLOCK.get(Identifier.parse(blockId))
                .map(net.minecraft.core.Holder.Reference::value)
                .orElseThrow(() -> new IllegalArgumentException("Unknown block " + blockId));
            BlockState state = block.defaultBlockState();
            for (String pair : properties) {
                String[] kv = pair.split("=", 2);
                net.minecraft.world.level.block.state.properties.Property<?> property =
                    block.getStateDefinition().getProperty(kv[0]);
                if (property == null) {
                    throw new IllegalArgumentException("Unknown property " + kv[0] + " on " + blockId);
                }
                Comparable<?> value = property.getValue(kv[1])
                    .orElseThrow(() -> new IllegalArgumentException("Bad value " + pair + " on " + blockId));
                state = withProperty(state, property, value);
            }
            return state;
        }
    }

    public static void main(String[] args) throws Exception {
        if (args.length < 4) {
            System.err.println("Usage: RegionInterop <write|verify> <regionFile> <chunkX> <chunkZ> [x,y,z,blockId]...");
            System.exit(2);
        }
        String mode = args[0];
        Path regionPath = Path.of(args[1]);
        ChunkPos pos = new ChunkPos(Integer.parseInt(args[2]), Integer.parseInt(args[3]));

        List<BlockSpec> specs = new ArrayList<>();
        boolean blockMode = mode.equals("write") || mode.equals("verify");
        for (int i = 4; i < args.length && blockMode; i++) {
            String[] parts = args[i].split(",", 4);
            // `blockId` or `blockId;key=value;key=value`
            String[] blockParts = parts[3].split(";");
            String[] properties = new String[blockParts.length - 1];
            System.arraycopy(blockParts, 1, properties, 0, properties.length);
            specs.add(new BlockSpec(
                Integer.parseInt(parts[0]),
                Integer.parseInt(parts[1]),
                Integer.parseInt(parts[2]),
                blockParts[0],
                properties
            ));
        }

        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();

        // Block-state half of vanilla's `PalettedContainerFactory`; the biome half needs a
        // datapack registry, so biome containers are checked structurally instead.
        Strategy<BlockState> blockStrategy = Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY);
        BlockState air = Blocks.AIR.defaultBlockState();
        PalettedContainerFactory factory = new PalettedContainerFactory(
            blockStrategy,
            air,
            PalettedContainer.codecRW(BlockState.CODEC, blockStrategy, air),
            null,
            null,
            null
        );
        LevelHeightAccessor height = LevelHeightAccessor.create(MIN_Y, HEIGHT);

        RegionStorageInfo info = new RegionStorageInfo("zcraft-interop", Level.OVERWORLD, "chunk");
        try (RegionFile region = new RegionFile(info, regionPath, regionPath.getParent(), false)) {
            if (mode.equals("write")) {
                writeChunk(region, pos, specs, factory, height);
                System.out.println("MCA_WRITE_OK");
            } else if (mode.equals("verify")) {
                verifyChunk(region, pos, specs, factory, height);
                System.out.println("MCA_VERIFY_OK");
            } else if (mode.equals("entities")) {
                int count = verifyEntities(region, pos);
                System.out.println("ENTITIES_OK " + count);
            } else if (mode.equals("writeentities")) {
                writeEntities(region, pos, args, height);
                System.out.println("MCA_WRITE_OK");
            } else if (mode.equals("blockentities")) {
                int count = verifyBlockEntities(region, pos);
                System.out.println("BLOCK_ENTITIES_OK " + count);
            } else if (mode.equals("phase6verify")) {
                verifyPhase6LightAndStructures(region, pos);
                System.out.println("PHASE6_MCA_OK");
            } else {
                throw new IllegalArgumentException("Unknown mode " + mode);
            }
        }
    }

    private static void verifyPhase6LightAndStructures(RegionFile region, ChunkPos pos) throws Exception {
        CompoundTag root;
        try (DataInputStream in = region.getChunkDataInputStream(pos)) {
            if (in == null) {
                throw new AssertionError("Chunk " + pos + " missing in region file");
            }
            root = NbtIo.read(in, NbtAccounter.unlimitedHeap());
        }
        if (root.getByteOr("isLightOn", (byte) 0) != 1) {
            throw new AssertionError("Expected isLightOn=1 in Phase 6 chunk");
        }
        ListTag sections = root.getListOrEmpty("sections");
        int skyCount = 0;
        int blockCount = 0;
        for (int i = 0; i < sections.size(); i++) {
            CompoundTag sec = sections.getCompoundOrEmpty(i);
            byte[] sky = sec.getByteArray("SkyLight").orElse(null);
            byte[] blk = sec.getByteArray("BlockLight").orElse(null);
            if (sky != null) {
                if (sky.length != 2048) {
                    throw new AssertionError("Invalid SkyLight length: " + sky.length);
                }
                skyCount++;
            }
            if (blk != null) {
                if (blk.length != 2048) {
                    throw new AssertionError("Invalid BlockLight length: " + blk.length);
                }
                blockCount++;
            }
        }
        if (skyCount == 0 || blockCount == 0) {
            throw new AssertionError("Expected non-zero SkyLight (" + skyCount + ") and BlockLight (" + blockCount + ") sections");
        }
        CompoundTag structures = root.getCompoundOrEmpty("structures");
        CompoundTag starts = structures.getCompoundOrEmpty("starts");
        CompoundTag village = starts.getCompoundOrEmpty("minecraft:village_plains");
        if (!village.getStringOr("id", "").equals("minecraft:village_plains")) {
            throw new AssertionError("Missing structures.starts.minecraft:village_plains.id");
        }
        if (village.getInt("references").isEmpty() || village.getList("Children").isEmpty()) {
            throw new AssertionError("Missing vanilla StructureStart references/Children fields");
        }
        CompoundTag refs = structures.getCompoundOrEmpty("References");
        long[] refArr = refs.getLongArray("minecraft:village_plains").orElse(new long[0]);
        if (refArr.length == 0) {
            throw new AssertionError("Missing structures.References.minecraft:village_plains");
        }
    }

    private static void writeChunk(
        RegionFile region,
        ChunkPos pos,
        List<BlockSpec> specs,
        PalettedContainerFactory factory,
        LevelHeightAccessor height
    ) throws Exception {
        Map<Integer, List<BlockSpec>> bySection = new HashMap<>();
        for (BlockSpec spec : specs) {
            bySection.computeIfAbsent(spec.y() >> 4, k -> new ArrayList<>()).add(spec);
        }

        ListTag sections = new ListTag();
        for (int sectionY = height.getMinSectionY(); sectionY <= height.getMaxSectionY(); sectionY++) {
            PalettedContainer<BlockState> blocks = factory.createForBlockStates();
            for (BlockSpec spec : bySection.getOrDefault(sectionY, List.of())) {
                blocks.set(spec.x() & 15, spec.y() & 15, spec.z() & 15, spec.state());
            }
            Tag encoded = factory.blockStatesContainerCodec()
                .encodeStart(NbtOps.INSTANCE, blocks)
                .getOrThrow();

            CompoundTag biomes = new CompoundTag();
            ListTag biomePalette = new ListTag();
            biomePalette.add(StringTag.valueOf(BIOME));
            biomes.put("palette", biomePalette);

            CompoundTag section = new CompoundTag();
            section.putByte("Y", (byte) sectionY);
            section.put("block_states", encoded);
            section.put("biomes", biomes);
            sections.add(section);
        }

        CompoundTag root = new CompoundTag();
        NbtUtils.addCurrentDataVersion(root);
        root.putInt("xPos", pos.x());
        root.putInt("yPos", height.getMinSectionY());
        root.putInt("zPos", pos.z());
        root.putLong("LastUpdate", 0L);
        root.putLong("InhabitedTime", 0L);
        root.putString("Status", "minecraft:full");
        root.put("sections", sections);

        // The region stream already applies the region compression, so write raw NBT
        try (DataOutputStream out = region.getChunkDataOutputStream(pos)) {
            NbtIo.write(root, out);
        }
        region.flush();
    }

    /** Structural check of a `biomes` container: string palette, no data for single entries. */
    private static void verifyBiomes(CompoundTag biomes) {
        ListTag palette = biomes.getListOrEmpty("palette");
        if (palette.isEmpty()) {
            throw new AssertionError("biomes container has an empty palette");
        }
        for (int i = 0; i < palette.size(); i++) {
            final int index = i;
            String id = palette.getString(i).orElseThrow(
                () -> new AssertionError("biome palette entry " + index + " is not a string")
            );
            Identifier.parse(id);
        }
        if (palette.size() == 1 && biomes.get("data") != null) {
            throw new AssertionError("single-entry biome palette must not carry data");
        }
    }

    /** Validates the chunk's `entities` list with vanilla's entity-type + field codecs. */
    private static int verifyEntities(RegionFile region, ChunkPos pos) throws Exception {
        CompoundTag root;
        try (DataInputStream in = region.getChunkDataInputStream(pos)) {
            root = NbtIo.read(in, NbtAccounter.unlimitedHeap());
        }
        RegistryAccess registries = RegistryAccess.fromRegistryOfRegistries(BuiltInRegistries.REGISTRY);
        ListTag entities = root.getListOrEmpty("entities");
        if (entities.isEmpty()) {
            throw new AssertionError("Chunk " + pos + " has no entities");
        }

        for (int i = 0; i < entities.size(); i++) {
            final int index = i;
            CompoundTag tag = entities.getCompound(i).orElseThrow(
                () -> new AssertionError("Entity " + index + " is not a compound")
            );
            ValueInput input = TagValueInput.create(ProblemReporter.DISCARDING, registries, tag);

            EntityType<?> type = EntityType.by(input)
                .orElseThrow(() -> new AssertionError("Entity " + index + " has an unresolvable id"));
            Vec3 entityPos = input.read("Pos", Vec3.CODEC)
                .orElseThrow(() -> new AssertionError("Entity " + index + " has no valid Pos"));
            input.read("Motion", Vec3.CODEC)
                .orElseThrow(() -> new AssertionError("Entity " + index + " has no valid Motion"));
            input.read("Rotation", Vec2.CODEC)
                .orElseThrow(() -> new AssertionError("Entity " + index + " has no valid Rotation"));
            input.read("UUID", UUIDUtil.CODEC)
                .orElseThrow(() -> new AssertionError("Entity " + index + " has no valid UUID"));
            String typeId = BuiltInRegistries.ENTITY_TYPE.getKey(type).toString();
            if (!typeId.equals("minecraft:item")) {
                input.read("Health", Codec.FLOAT)
                    .orElseThrow(() -> new AssertionError("Entity " + index + " has no valid Health"));
            } else {
                CompoundTag item = tag.getCompound("Item")
                    .orElseThrow(() -> new AssertionError("Item entity " + index + " has no Item tag"));
                String itemId = item.getStringOr("id", "");
                if (BuiltInRegistries.ITEM.get(Identifier.parse(itemId)).isEmpty()) {
                    throw new AssertionError("Item entity " + index + " has unknown item id " + itemId);
                }
                if (item.getInt("count").isEmpty()) {
                    throw new AssertionError("Item entity " + index + " has no count");
                }
                Optional<CompoundTag> components = item.getCompound("components");
                if (components.isPresent()) {
                    CompoundTag patch = components.get();
                    patch.getInt("minecraft:damage").ifPresent(damage -> {
                        if (damage < 0) {
                            throw new AssertionError("Negative damage on entity " + index);
                        }
                    });
                    Tag name = patch.get("minecraft:custom_name");
                    if (name != null) {
                        ComponentSerialization.CODEC
                            .parse(registries.createSerializationContext(NbtOps.INSTANCE), name)
                            .getOrThrow(msg -> new AssertionError("Bad custom_name: " + msg));
                    }
                }
            }
            System.out.println("  entity " + index + ": " + typeId + " at " + entityPos);
        }
        return entities.size();
    }

    /** Writes a chunk whose `entities` list holds vanilla-encoded entity tags. */
    private static void writeEntities(RegionFile region, ChunkPos pos, String[] args, LevelHeightAccessor height) throws Exception {
        RegistryAccess registries = RegistryAccess.fromRegistryOfRegistries(BuiltInRegistries.REGISTRY);
        ListTag entities = new ListTag();
        for (int i = 4; i < args.length; i++) {
            String[] parts = args[i].split("\\|", -1);
            if (parts.length != 8) {
                throw new IllegalArgumentException("Bad entity spec " + args[i]);
            }
            String entityId = parts[0];
            TagValueOutput out = TagValueOutput.createWithContext(ProblemReporter.DISCARDING, registries);
            out.putString("id", entityId);
            out.store("Pos", Vec3.CODEC, new Vec3(
                Double.parseDouble(parts[1]),
                Double.parseDouble(parts[2]),
                Double.parseDouble(parts[3])
            ));
            out.store("Motion", Vec3.CODEC, Vec3.ZERO);
            out.store("Rotation", Vec2.CODEC, new Vec2(0.0F, 0.0F));
            out.store("UUID", UUIDUtil.CODEC, UUID.nameUUIDFromBytes(args[i].getBytes(java.nio.charset.StandardCharsets.UTF_8)));

            if (entityId.equals("minecraft:item")) {
                ValueOutput item = out.child("Item");
                item.putString("id", parts[4]);
                item.putInt("count", Integer.parseInt(parts[5]));
                if (!parts[6].isEmpty() || !parts[7].isEmpty()) {
                    ValueOutput components = item.child("components");
                    if (!parts[6].isEmpty()) {
                        components.putInt("minecraft:damage", Integer.parseInt(parts[6]));
                    }
                    if (!parts[7].isEmpty()) {
                        components.store(
                            "minecraft:custom_name",
                            ComponentSerialization.CODEC,
                            Component.literal(parts[7])
                        );
                    }
                }
                out.putShort("PickupDelay", (short) 0);
                out.putShort("Age", (short) 0);
            } else {
                out.store("Health", Codec.FLOAT, 8.0F);
            }
            entities.add(out.buildResult());
        }

        CompoundTag root = new CompoundTag();
        NbtUtils.addCurrentDataVersion(root);
        root.putInt("xPos", pos.x());
        root.putInt("yPos", height.getMinSectionY());
        root.putInt("zPos", pos.z());
        root.putString("Status", "minecraft:full");
        root.put("entities", entities);

        try (DataOutputStream out = region.getChunkDataOutputStream(pos)) {
            NbtIo.write(root, out);
        }
        region.flush();
    }

    private static void verifyChunk(
        RegionFile region,
        ChunkPos pos,
        List<BlockSpec> specs,
        PalettedContainerFactory factory,
        LevelHeightAccessor height
    ) throws Exception {
        if (!region.hasChunk(pos)) {
            throw new AssertionError("Chunk " + pos + " missing from " + region.getPath());
        }
        CompoundTag root;
        // The region stream already decompresses the payload
        try (DataInputStream in = region.getChunkDataInputStream(pos)) {
            root = NbtIo.read(in, NbtAccounter.unlimitedHeap());
        }

        int dataVersion = NbtUtils.getDataVersion(root);
        int expectedDataVersion = SharedConstants.getCurrentVersion().dataVersion().version();
        if (dataVersion != expectedDataVersion) {
            throw new AssertionError("DataVersion " + dataVersion + " != " + expectedDataVersion);
        }
        if (root.getIntOr("xPos", Integer.MIN_VALUE) != pos.x() || root.getIntOr("zPos", Integer.MIN_VALUE) != pos.z()) {
            throw new AssertionError("Chunk position mismatch: " + root.getIntOr("xPos", 0) + "," + root.getIntOr("zPos", 0));
        }
        if (!root.getStringOr("Status", "").equals("minecraft:full")) {
            throw new AssertionError("Unexpected chunk status: " + root.getStringOr("Status", "<missing>"));
        }

        ListTag sections = root.getListOrEmpty("sections");
        Map<Integer, PalettedContainer<BlockState>> decoded = new HashMap<>();
        Codec<PalettedContainer<BlockState>> blockCodec = factory.blockStatesContainerCodec();
        for (int i = 0; i < sections.size(); i++) {
            final int sectionIndex = i;
            CompoundTag section = sections.getCompound(i).orElseThrow(
                () -> new AssertionError("Section " + sectionIndex + " is not a compound")
            );
            int sectionY = section.getByteOr("Y", (byte) 0);
            PalettedContainer<BlockState> blocks = blockCodec
                .parse(NbtOps.INSTANCE, section.getCompoundOrEmpty("block_states"))
                .getOrThrow(msg -> new AssertionError("block_states decode failed: " + msg));
            verifyBiomes(section.getCompoundOrEmpty("biomes"));
            decoded.put(sectionY, blocks);
        }

        int expectedSections = height.getSectionsCount();
        if (decoded.size() != expectedSections) {
            throw new AssertionError("Expected " + expectedSections + " sections, decoded " + decoded.size());
        }

        for (BlockSpec spec : specs) {
            PalettedContainer<BlockState> blocks = decoded.get(spec.y() >> 4);
            if (blocks == null) {
                throw new AssertionError("Missing section for y=" + spec.y());
            }
            BlockState actual = blocks.get(spec.x() & 15, spec.y() & 15, spec.z() & 15);
            BlockState expected = spec.state();
            if (!actual.equals(expected)) {
                throw new AssertionError(
                    "Block mismatch at " + spec.x() + "," + spec.y() + "," + spec.z()
                        + ": expected " + expected + ", got " + actual
                );
            }
        }
        if (decoded.get(height.getMinSectionY()).get(0, 0, 0).getBlock() == Blocks.AIR) {
            throw new AssertionError("Bottom section should not be empty air");
        }
    }

    /** Validates `block_entities` (Chest w/ enchanted items, SignText, Furnace, Hopper) via vanilla codecs. */
    private static int verifyBlockEntities(RegionFile region, ChunkPos pos) throws Exception {
        CompoundTag root;
        try (DataInputStream in = region.getChunkDataInputStream(pos)) {
            root = NbtIo.read(in, NbtAccounter.unlimitedHeap());
        }
        RegistryAccess registries = RegistryAccess.fromRegistryOfRegistries(BuiltInRegistries.REGISTRY);
        var ops = registries.createSerializationContext(NbtOps.INSTANCE);
        ListTag bes = root.getListOrEmpty("block_entities");
        if (bes.isEmpty()) {
            throw new AssertionError("Chunk " + pos + " has no block_entities");
        }
        for (int i = 0; i < bes.size(); i++) {
            final int index = i;
            CompoundTag be = bes.getCompound(i).orElseThrow(
                () -> new AssertionError("BlockEntity " + index + " is not a compound")
            );
            String id = be.getStringOr("id", "");
            if (BuiltInRegistries.BLOCK_ENTITY_TYPE.get(Identifier.parse(id)).isEmpty()) {
                throw new AssertionError("Unknown block_entity id " + id);
            }
            be.getInt("x").orElseThrow();
            be.getInt("y").orElseThrow();
            be.getInt("z").orElseThrow();
            if (id.equals("minecraft:sign")) {
                var front = net.minecraft.world.level.block.entity.SignText.CODEC
                    .parse(ops, be.getCompoundOrEmpty("front_text"))
                    .getOrThrow(msg -> new AssertionError("Sign front_text decode failed: " + msg));
                net.minecraft.world.level.block.entity.SignText.CODEC
                    .parse(ops, be.getCompoundOrEmpty("back_text"))
                    .getOrThrow(msg -> new AssertionError("Sign back_text decode failed: " + msg));
                if (!front.getMessages(false).get(0).getString().equals("Hello")) {
                    throw new AssertionError("Unexpected sign line 0: " + front.getMessages(false).get(0).getString());
                }
            } else {
                ListTag items = be.getListOrEmpty("Items");
                for (int s = 0; s < items.size(); s++) {
                    CompoundTag item = items.getCompound(s).orElseThrow();
                    String itemId = item.getStringOr("id", "");
                    if (BuiltInRegistries.ITEM.get(Identifier.parse(itemId)).isEmpty()) {
                        throw new AssertionError("Unknown item in " + id + ": " + itemId);
                    }
                    item.getCompound("components").ifPresent(patch -> {
                        Tag customName = patch.get("minecraft:custom_name");
                        if (customName != null) {
                            ComponentSerialization.CODEC.parse(ops, customName)
                                .getOrThrow(msg -> new AssertionError("Bad custom_name: " + msg));
                        }
                    });
                }
            }
        }
        return bes.size();
    }
}
