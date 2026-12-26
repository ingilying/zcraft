// Offline 26.3 reference. Uses the unpatched Mojang classes from Paper's build.
// Each frame contains independent world edits followed by ZCraft chunk packet bodies.
import java.io.DataInputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.server.packs.resources.MultiPackResourceManager;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.lighting.LevelLightEngine;

public class ChunkLightParity implements LightChunkGetter {
    final Map<ChunkPos, ProtoChunk> chunks = new LinkedHashMap<>();
    final RegistryAccess.Frozen registries;
    final PalettedContainerFactory factory;
    final LevelLightEngine engine;

    ChunkLightParity(RegistryAccess.Frozen registries) {
        this.registries = registries;
        factory = PalettedContainerFactory.create(registries);
        for (int z = -1; z <= 0; z++) for (int x = -1; x <= 0; x++) {
            var pos = new ChunkPos(x, z);
            chunks.put(pos, new ProtoChunk(pos, UpgradeData.EMPTY, LevelHeightAccessor.create(-64, 384), factory, null));
        }
        engine = new LevelLightEngine(this, true, true);
    }

    public ProtoChunk getChunkForLighting(int x, int z) { return chunks.get(new ChunkPos(x, z)); }
    public BlockGetter getLevel() { return getChunkForLighting(0, 0); }

    void frame(DataInputStream input, int step) throws Exception {
        int count = input.readInt();
        for (int i = 0; i < count; i++) {
            var p = new BlockPos(input.readInt(), input.readInt(), input.readInt());
            var c = getChunkForLighting(p.getX() >> 4, p.getZ() >> 4);
            c.setBlockState(p, Block.stateById(input.readInt()), 0);
            if (step > 0) {
                c.getSkyLightSources().update(c, p.getX() & 15, p.getY(), p.getZ() & 15);
                engine.checkBlock(p);
            }
        }
        chunks.forEach((pos, c) -> {
            if (step == 0) c.initializeLightSources();
            for (int i = 0; i < c.getSectionsCount(); i++) {
                engine.updateSectionStatus(SectionPos.of(pos, c.getSectionYFromSectionIndex(i)), c.getSection(i).hasOnlyAir());
            }
        });
        if (step == 0) {
            for (var pos : chunks.keySet()) engine.setLightEnabled(pos, true);
            for (var pos : chunks.keySet()) engine.propagateLightSources(pos);
        }
        while (engine.hasLightWork()) engine.runLightUpdates();
        for (var pos : chunks.keySet()) {
            ChunkPacketCheck.read(input, step, pos, chunks.get(pos), registries, engine);
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var packs = ServerPacksSource.createVanillaTrustedRepository();
        packs.reload();
        packs.setSelected(List.of("vanilla"));
        try (var resources = new MultiPackResourceManager(PackType.SERVER_DATA, packs.openAllSelected());
             var input = new DataInputStream(Files.newInputStream(Path.of(args[0])))) {
            var test = new ChunkLightParity(PaperFullWorldgenDump.loadRegistries(resources));
            int frames = input.readInt();
            for (int i = 0; i < frames; i++) test.frame(input, i);
            if (input.read() != -1) throw new AssertionError("trailing fixture data");
            System.out.println("CHUNK_LIGHT_OK " + frames);
        }
    }
}
