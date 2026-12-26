// Decode ZCraft packets with the reference server's own codec and check their semantics.
import io.netty.buffer.Unpooled;
import java.io.DataInputStream;
import java.util.*;
import net.minecraft.core.*;
import net.minecraft.network.RegistryFriendlyByteBuf;
import net.minecraft.network.protocol.game.ClientboundLightUpdatePacket;
import net.minecraft.network.protocol.game.ClientboundLightUpdatePacketData;
import net.minecraft.network.protocol.game.ClientboundLevelChunkWithLightPacket;
import net.minecraft.world.level.*;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.lighting.LevelLightEngine;

final class ChunkPacketCheck {
    static void read(DataInputStream input, int step, ChunkPos pos, ChunkAccess chunk,
                     RegistryAccess registries, LevelLightEngine engine) throws Exception {
        byte[] body = input.readNBytes(input.readInt());
        var buf = new RegistryFriendlyByteBuf(Unpooled.wrappedBuffer(body), registries);
        try {
            var packet = ClientboundLevelChunkWithLightPacket.STREAM_CODEC.decode(buf);
            if (buf.isReadable() || packet.x() != pos.x() || packet.z() != pos.z())
                throw new AssertionError("invalid packet framing or position " + pos);
            check(step, pos, packet, chunk, PalettedContainerFactory.create(registries), engine);
        } finally {
            buf.release();
        }
        if (step > 0) {
            var update = Unpooled.wrappedBuffer(input.readNBytes(input.readInt()));
            try {
                var packet = ClientboundLightUpdatePacket.STREAM_CODEC.decode(update);
                if (update.isReadable() || packet.x() != pos.x() || packet.z() != pos.z())
                    throw new AssertionError("invalid light update " + pos);
                checkLight(step, pos, packet.lightData(), chunk, engine);
            } finally {
                update.release();
            }
        }
    }

    static void check(int step, ChunkPos pos, ClientboundLevelChunkWithLightPacket packet,
                      ChunkAccess chunk, PalettedContainerFactory factory, LevelLightEngine engine) {
        var light = packet.lightData();
        var sections = packet.chunkData().getReadBuffer();
        for (int i = 0; i < chunk.getSectionsCount(); i++) {
            var section = new LevelChunkSection(factory);
            section.read(sections);
            for (int j = 0; j < 4096; j++) {
                int x = j & 15, y = j >> 8, z = (j >> 4) & 15;
                if (section.getBlockState(x,y,z) != chunk.getSection(i).getBlockState(x,y,z))
                    throw new AssertionError("block state mismatch " + pos + " section " + i + " cell " + j);
            }
        }
        if (sections.isReadable()) throw new AssertionError("trailing section bytes");
        checkLight(step, pos, light, chunk, engine);
        var types = EnumSet.of(Heightmap.Types.MOTION_BLOCKING, Heightmap.Types.WORLD_SURFACE);
        if (chunk instanceof ProtoChunk) Heightmap.primeHeightmaps(chunk, types);
        for (var type : types) {
            if (!Arrays.equals(chunk.getOrCreateHeightmapUnprimed(type).getRawData(), packet.chunkData().getHeightmaps().get(type)))
                throw new AssertionError("heightmap " + type + " frame " + step + " chunk " + pos);
        }
    }

    static void checkLight(int step, ChunkPos pos, ClientboundLightUpdatePacketData light,
                           ChunkAccess chunk, LevelLightEngine engine) {
        var cursor = new BlockPos.MutableBlockPos();
        for (var channel : LightLayer.values()) {
            boolean sky = channel == LightLayer.SKY;
            var mask = sky ? light.skyYMask() : light.blockYMask();
            var empty = sky ? light.emptySkyYMask() : light.emptyBlockYMask();
            var updates = sky ? light.skyUpdates() : light.blockUpdates();
            var listener = engine.getLayerListener(channel);
            int n = chunk.getSectionsCount() + 2;
            if (mask.intersects(empty) || mask.cardinality() != updates.size()
                    || mask.length() > n || empty.length() > n || mask.cardinality() + empty.cardinality() != n)
                throw new AssertionError("inconsistent masks " + channel);
            int next = 0;
            for (int i = 0; i < n; i++) {
                var layer = mask.get(i) ? new DataLayer(updates.get(next++)) : new DataLayer();
                for (int j = 0; j < 4096; j++) {
                    int x = j & 15, y = j >> 8, z = (j >> 4) & 15;
                    cursor.set(pos.x()*16+x, (chunk.getMinSectionY()+i-1)*16+y, pos.z()*16+z);
                    int expected = listener.getLightValue(cursor);
                    int actual = layer.get(x,y,z);
                    if (expected != actual) throw new AssertionError("frame " + step + " " + channel
                        + " " + cursor + " expected " + expected + " got " + actual);
                }
            }
        }
    }
}
