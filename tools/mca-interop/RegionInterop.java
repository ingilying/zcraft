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
// Compile/run like tools/vanilla-client-test/VanillaHeadlessClient.java (same classpath).

import com.mojang.serialization.Codec;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.nio.file.Path;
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
    private static final int MIN_Y = -64;
    private static final int HEIGHT = 384;
    private static final String BIOME = "minecraft:plains";

    private record BlockSpec(int x, int y, int z, String blockId) {
        BlockState state() {
            Block block = BuiltInRegistries.BLOCK.get(Identifier.parse(blockId))
                .map(net.minecraft.core.Holder.Reference::value)
                .orElseThrow(() -> new IllegalArgumentException("Unknown block " + blockId));
            return block.defaultBlockState();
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
        for (int i = 4; i < args.length; i++) {
            String[] parts = args[i].split(",", 4);
            specs.add(new BlockSpec(
                Integer.parseInt(parts[0]),
                Integer.parseInt(parts[1]),
                Integer.parseInt(parts[2]),
                parts[3]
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
            } else {
                throw new IllegalArgumentException("Unknown mode " + mode);
            }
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
            String actualId = BuiltInRegistries.BLOCK.getKey(actual.getBlock()).toString();
            if (!actualId.equals(spec.blockId())) {
                throw new AssertionError(
                    "Block mismatch at " + spec.x() + "," + spec.y() + "," + spec.z()
                        + ": expected " + spec.blockId() + ", got " + actualId
                );
            }
        }
        if (decoded.get(height.getMinSectionY()).get(0, 0, 0).getBlock() == Blocks.AIR) {
            throw new AssertionError("Bottom section should not be empty air");
        }
    }
}
