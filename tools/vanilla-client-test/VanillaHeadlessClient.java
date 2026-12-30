import io.netty.buffer.Unpooled;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.net.InetSocketAddress;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.MappedRegistry;
import net.minecraft.core.RegistrationInfo;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.RegistrySynchronization;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.network.Connection;
import net.minecraft.network.DisconnectionDetails;
import net.minecraft.network.FriendlyByteBuf;
import net.minecraft.network.PacketListener;
import net.minecraft.network.RegistryFriendlyByteBuf;
import net.minecraft.network.protocol.Packet;
import net.minecraft.network.protocol.common.ClientboundCustomPayloadPacket;
import net.minecraft.network.protocol.common.ClientboundDisconnectPacket;
import net.minecraft.network.protocol.common.ClientboundKeepAlivePacket;
import net.minecraft.network.protocol.common.ClientboundUpdateTagsPacket;
import net.minecraft.network.protocol.common.ServerboundClientInformationPacket;
import net.minecraft.network.protocol.common.ServerboundKeepAlivePacket;
import net.minecraft.network.protocol.configuration.ClientConfigurationPacketListener;
import net.minecraft.network.protocol.configuration.ClientboundFinishConfigurationPacket;
import net.minecraft.network.protocol.configuration.ClientboundRegistryDataPacket;
import net.minecraft.network.protocol.configuration.ClientboundSelectKnownPacks;
import net.minecraft.network.protocol.configuration.ClientboundUpdateEnabledFeaturesPacket;
import net.minecraft.network.protocol.configuration.ConfigurationProtocols;
import net.minecraft.network.protocol.configuration.ServerboundFinishConfigurationPacket;
import net.minecraft.network.protocol.configuration.ServerboundSelectKnownPacks;
import net.minecraft.network.protocol.game.ClientGamePacketListener;
import net.minecraft.network.protocol.game.ClientboundAddEntityPacket;
import net.minecraft.network.protocol.game.ClientboundBlockChangedAckPacket;
import net.minecraft.network.protocol.game.ClientboundBlockEntityDataPacket;
import net.minecraft.network.protocol.game.ClientboundBlockEventPacket;
import net.minecraft.network.protocol.game.ClientboundBlockUpdatePacket;
import net.minecraft.network.protocol.game.ClientboundBossEventPacket;
import net.minecraft.network.protocol.game.ClientboundBundlePacket;
import net.minecraft.network.protocol.game.ClientboundChunkBatchFinishedPacket;
import net.minecraft.network.protocol.game.ClientboundChunkBatchStartPacket;
import net.minecraft.network.protocol.game.ClientboundCommandsPacket;
import net.minecraft.network.protocol.game.ClientboundContainerClosePacket;
import net.minecraft.network.protocol.game.ClientboundContainerSetContentPacket;
import net.minecraft.network.protocol.game.ClientboundContainerSetSlotPacket;
import net.minecraft.network.protocol.game.ClientboundEntityPositionSyncPacket;
import net.minecraft.network.protocol.game.ClientboundExplodePacket;
import net.minecraft.network.protocol.game.ClientboundGameEventPacket;
import net.minecraft.network.protocol.game.ClientboundLevelChunkWithLightPacket;
import net.minecraft.network.protocol.game.ClientboundLevelParticlesPacket;
import net.minecraft.network.protocol.game.ClientboundLightUpdatePacket;
import net.minecraft.network.protocol.game.ClientboundLoginPacket;
import net.minecraft.network.protocol.game.ClientboundMoveEntityPacket;
import net.minecraft.network.protocol.game.ClientboundOpenScreenPacket;
import net.minecraft.network.protocol.game.ClientboundOpenSignEditorPacket;
import net.minecraft.network.protocol.game.ClientboundPlayerAbilitiesPacket;
import net.minecraft.network.protocol.game.ClientboundPlayerInfoUpdatePacket;
import net.minecraft.network.protocol.game.ClientboundPlayerPositionPacket;
import net.minecraft.network.protocol.game.ClientboundRemoveEntitiesPacket;
import net.minecraft.network.protocol.game.ClientboundRespawnPacket;
import net.minecraft.network.protocol.game.ClientboundSetChunkCacheCenterPacket;
import net.minecraft.network.protocol.game.ClientboundSetDefaultSpawnPositionPacket;
import net.minecraft.network.protocol.game.ClientboundSetEntityDataPacket;
import net.minecraft.network.protocol.game.ClientboundSetTimePacket;
import net.minecraft.network.protocol.game.ClientboundSystemChatPacket;
import net.minecraft.network.protocol.game.ClientboundUpdateAttributesPacket;
import net.minecraft.network.protocol.game.GameProtocols;
import net.minecraft.network.protocol.game.ServerboundAttackPacket;
import net.minecraft.network.protocol.game.ServerboundChatCommandPacket;
import net.minecraft.network.protocol.game.ServerboundContainerClickPacket;
import net.minecraft.network.protocol.game.ServerboundContainerClosePacket;
import net.minecraft.network.protocol.game.ServerboundMovePlayerPacket;
import net.minecraft.network.protocol.game.ServerboundPlayerActionPacket;
import net.minecraft.network.protocol.game.ServerboundPlayerInputPacket;
import net.minecraft.network.protocol.game.ServerboundPunchPacket;
import net.minecraft.network.protocol.game.ServerboundSetCreativeModeSlotPacket;
import net.minecraft.network.protocol.game.ServerboundSignUpdatePacket;
import net.minecraft.network.protocol.game.ServerboundUseItemOnPacket;
import net.minecraft.network.protocol.login.ClientLoginPacketListener;
import net.minecraft.network.protocol.login.ClientboundLoginCompressionPacket;
import net.minecraft.network.protocol.login.ClientboundLoginDisconnectPacket;
import net.minecraft.network.protocol.login.ClientboundLoginFinishedPacket;
import net.minecraft.network.protocol.login.ServerboundHelloPacket;
import net.minecraft.network.protocol.login.ServerboundLoginAcknowledgedPacket;
import net.minecraft.network.protocol.ping.ClientboundPongResponsePacket;
import net.minecraft.network.protocol.ping.ServerboundPingRequestPacket;
import net.minecraft.network.protocol.status.ClientStatusPacketListener;
import net.minecraft.network.protocol.status.ClientboundStatusResponsePacket;
import net.minecraft.network.protocol.status.ServerboundStatusRequestPacket;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.network.EventLoopGroupHolder;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.VanillaPackResources;
import net.minecraft.server.packs.VanillaPackResourcesBuilder;
import net.minecraft.server.packs.resources.MultiPackResourceManager;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.LevelChunkSection;
import net.minecraft.world.level.chunk.PalettedContainerFactory;
import net.minecraft.world.phys.Vec3;
import net.minecraft.world.phys.BlockHitResult;

/**
 * Headless Minecraft 26.3 integration test client powered directly by Mojang's vanilla
 * {@code net.minecraft.network.Connection}, Netty pipeline, {@code StreamCodec}s,
 * {@code RegistryDataLoader}, and {@code LevelChunkSection}.
 */
public final class VanillaHeadlessClient {
    public static void main(String[] args) throws Exception {
        if (args.length < 2) {
            System.err.println("Usage: VanillaHeadlessClient <host> <port> [playerName]");
            System.exit(2);
        }
        String host = args[0];
        int port = Integer.parseInt(args[1]);
        String playerName = args.length >= 3 ? args[2] : "VanillaBot";
        java.nio.file.Path dataDir = args.length >= 4 ? java.nio.file.Path.of(args[3]) : null;
        String expectedFloor = args.length >= 5 ? args[4] : "minecraft:stone";
        String scenario = args.length >= 6 ? args[5] : "default";

        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        org.apache.logging.log4j.core.config.Configurator.setLevel(
            "net.minecraft.network.Connection",
            org.apache.logging.log4j.Level.DEBUG
        );

        EventLoopGroupHolder eventLoop = EventLoopGroupHolder.remote(false);
        try {
            runStatusCheck(host, port, eventLoop);
            runFullPlaySession(host, port, playerName, dataDir, expectedFloor, scenario, eventLoop);
            System.out.println("VANILLA_HEADLESS_OK");
        } finally {
            eventLoop.eventLoopGroup().shutdownGracefully(0, 1, TimeUnit.SECONDS).syncUninterruptibly();
        }
        System.exit(0);
    }

    private static void runStatusCheck(String host, int port, EventLoopGroupHolder eventLoop) throws Exception {
        CompletableFuture<ClientboundStatusResponsePacket> statusFut = new CompletableFuture<>();
        CompletableFuture<Long> pongFut = new CompletableFuture<>();
        Connection conn = Connection.connectToServer(new InetSocketAddress(host, port), eventLoop, null);

        ClientStatusPacketListener listener = new ClientStatusPacketListener() {
            @Override
            public void handleStatusResponse(ClientboundStatusResponsePacket pkt) {
                statusFut.complete(pkt);
                conn.send(new ServerboundPingRequestPacket(987654321L));
            }

            @Override
            public void handlePongResponse(ClientboundPongResponsePacket pkt) {
                pongFut.complete(pkt.time());
            }

            @Override
            public void onDisconnect(DisconnectionDetails details) {
                if (!pongFut.isDone()) {
                    pongFut.completeExceptionally(new RuntimeException("Status disconnected: " + details.reason().getString()));
                }
            }

            @Override
            public boolean isAcceptingMessages() {
                return conn.isConnected();
            }
        };

        conn.initiateServerboundStatusConnection(host, port, listener);
        conn.send(ServerboundStatusRequestPacket.INSTANCE);

        ClientboundStatusResponsePacket status = statusFut.get(5, TimeUnit.SECONDS);
        long pong = pongFut.get(5, TimeUnit.SECONDS);
        if (pong != 987654321L) {
            throw new AssertionError("Expected pong 987654321, got " + pong);
        }
        int proto = status.status().version().orElseThrow().protocol();
        if (proto != SharedConstants.getProtocolVersion()) {
            throw new AssertionError("Protocol mismatch: server=" + proto + " vanilla=" + SharedConstants.getProtocolVersion());
        }
        System.out.println("[Status] OK: version=" + status.status().version().get().name() + " protocol=" + proto);
    }


    private static ClientboundBlockUpdatePacket awaitBlockUpdate(
        java.util.concurrent.LinkedBlockingQueue<ClientboundBlockUpdatePacket> queue,
        BlockPos pos,
        long timeoutMs
    ) throws Exception {
        long deadline = System.currentTimeMillis() + timeoutMs;
        List<String> seen = new ArrayList<>();
        while (true) {
            long remaining = deadline - System.currentTimeMillis();
            if (remaining <= 0) {
                throw new AssertionError("Timed out waiting for block update at " + pos + ", seen=" + seen);
            }
            ClientboundBlockUpdatePacket pkt = queue.poll(remaining, TimeUnit.MILLISECONDS);
            if (pkt == null) {
                continue;
            }
            if (pkt.getPos().equals(pos)) {
                return pkt;
            }
            seen.add(pkt.getPos() + "=" + pkt.getBlockState());
        }
    }

    private static ClientboundContainerSetContentPacket clickPlayerInventory(
        Connection conn,
        java.util.concurrent.LinkedBlockingQueue<ClientboundContainerSetContentPacket> updates,
        ClientboundContainerSetContentPacket inventory,
        int slot,
        net.minecraft.world.inventory.ContainerInput input
    ) throws InterruptedException {
        updates.clear();
        conn.send(new ServerboundContainerClickPacket(
            0, inventory.stateId(), (short) slot, (byte) 0, input,
            new it.unimi.dsi.fastutil.ints.Int2ObjectOpenHashMap<>(), net.minecraft.network.HashedStack.EMPTY
        ));
        var update = updates.poll(5, TimeUnit.SECONDS);
        if (update == null) {
            throw new AssertionError("No inventory update after clicking slot " + slot);
        }
        return update;
    }

    private static ClientboundBlockChangedAckPacket awaitAck(
        java.util.concurrent.LinkedBlockingQueue<ClientboundBlockChangedAckPacket> queue,
        int sequence,
        long timeoutMs
    ) throws Exception {
        long deadline = System.currentTimeMillis() + timeoutMs;
        while (true) {
            long remaining = deadline - System.currentTimeMillis();
            if (remaining <= 0) {
                throw new AssertionError("Timed out waiting for block changed ack seq=" + sequence);
            }
            ClientboundBlockChangedAckPacket pkt = queue.poll(remaining, TimeUnit.MILLISECONDS);
            if (pkt != null && pkt.sequence() == sequence) {
                return pkt;
            }
        }
    }

    private static String awaitChat(
        java.util.concurrent.LinkedBlockingQueue<ClientboundSystemChatPacket> queue,
        String needle,
        long timeoutMs
    ) throws Exception {
        long deadline = System.currentTimeMillis() + timeoutMs;
        List<String> seen = new ArrayList<>();
        while (true) {
            long remaining = deadline - System.currentTimeMillis();
            if (remaining <= 0) {
                throw new AssertionError("Timed out waiting for chat containing '" + needle + "', seen=" + seen);
            }
            ClientboundSystemChatPacket pkt = queue.poll(remaining, TimeUnit.MILLISECONDS);
            if (pkt == null) {
                continue;
            }
            String text = pkt.content().getString();
            if (text.contains(needle)) {
                return text;
            }
            seen.add(text);
        }
    }

    /**
     * Anti-Xray regression: a buried ore must be obfuscated in the chunk packet and revealed
     * by a block update once the block covering it is broken.
     */
    private static void runAntiXrayScenario(
        Connection conn,
        PalettedContainerFactory palFactory,
        List<ClientboundLevelChunkWithLightPacket> receivedChunks,
        AtomicReference<CompletableFuture<ClientboundChunkBatchFinishedPacket>> activeBatchFinishedRef,
        java.util.concurrent.LinkedBlockingQueue<ClientboundBlockUpdatePacket> blockUpdates,
        java.util.concurrent.LinkedBlockingQueue<ClientboundBlockChangedAckPacket> blockAcks,
        java.util.concurrent.LinkedBlockingQueue<ClientboundSystemChatPacket> chats
    ) throws Exception {
        BlockPos orePos = new BlockPos(80, -50, 0);
        BlockPos coverPos = new BlockPos(80, -49, 0);

        // 1. Bury a diamond ore in chunk (5, 0), outside the current view so no update leaks
        conn.send(new ServerboundChatCommandPacket("setblock 80 -50 0 minecraft:diamond_ore"));
        awaitChat(chats, "diamond_ore", 5000);

        // 2. Teleport next to it and wait for the chunk batch
        receivedChunks.clear();
        CompletableFuture<ClientboundChunkBatchFinishedPacket> batchFut = new CompletableFuture<>();
        activeBatchFinishedRef.set(batchFut);
        conn.send(new ServerboundChatCommandPacket("tp 80.5 -48 0.5"));
        awaitChat(chats, "Teleported", 5000);
        batchFut.get(5, TimeUnit.SECONDS);
        ClientboundLevelChunkWithLightPacket chunk = receivedChunks.stream()
            .filter(c -> c.x() == 5 && c.z() == 0)
            .findFirst()
            .orElseThrow(() -> new AssertionError("Missing chunk (5, 0), got " + receivedChunks.size() + " chunks"));

        // 3. The chunk packet must carry the replacement block, not the ore
        FriendlyByteBuf buf = chunk.chunkData().getReadBuffer();
        LevelChunkSection section0 = new LevelChunkSection(palFactory);
        section0.read(buf);
        BlockState hidden = section0.getBlockState(0, 14, 0); // y = -50 -> section 0, local 14
        String hiddenId = BuiltInRegistries.BLOCK.getKey(hidden.getBlock()).toString();
        if (hiddenId.equals("minecraft:diamond_ore")) {
            throw new AssertionError("Anti-Xray: buried ore was sent un-obfuscated in the chunk packet");
        }
        if (!hiddenId.equals("minecraft:deepslate")) {
            throw new AssertionError("Expected deepslate replacement for buried ore, got " + hiddenId);
        }
        for (int i = 1; i < 24; i++) {
            new LevelChunkSection(palFactory).read(buf);
        }
        if (buf.readableBytes() != 0) {
            throw new AssertionError("Trailing bytes in chunk (5, 0) buffer: " + buf.readableBytes());
        }

        // 4. Breaking the stone cover reveals the hidden ore below
        conn.send(new ServerboundPlayerActionPacket(
            ServerboundPlayerActionPacket.Action.START_DESTROY_BLOCK,
            coverPos,
            Direction.UP,
            9
        ));
        ClientboundBlockUpdatePacket coverUpd = awaitBlockUpdate(blockUpdates, coverPos, 5000);
        if (!coverUpd.getBlockState().isAir()) {
            throw new AssertionError("Cover block was not broken: " + coverUpd.getBlockState());
        }
        ClientboundBlockUpdatePacket revealUpd = awaitBlockUpdate(blockUpdates, orePos, 5000);
        String revealId = BuiltInRegistries.BLOCK.getKey(revealUpd.getBlockState().getBlock()).toString();
        if (!revealId.equals("minecraft:diamond_ore")) {
            throw new AssertionError("Expected revealed minecraft:diamond_ore, got " + revealId);
        }
        awaitAck(blockAcks, 9, 5000);
        System.out.println("[Play/AntiXray] OK: chunk sent " + hiddenId + " at " + orePos
            + ", revealed " + revealId + " after breaking " + coverPos);
    }

    /**
     * Phase 5 protocol & block-entity regression against real MC 26.3 StreamCodecs:
     * - Creative item with DataComponents (damage, unbreakable, custom_name, enchantments) + drop -> SetEntityData
     * - Sign edit (2 non-empty + 2 empty lines) -> OpenSignEditor + SignUpdate + BlockEntityData + SignText.CODEC
     * - Chest GUI open/close -> OpenScreen + BlockEvent + ContainerClose
     * - Chunk packet containing Sign & Chest BlockEntityInfo (`OPTIONAL_COMPOUND_TAG`)
     */
    private static void runPhase5Scenario(
        Connection conn,
        RegistryAccess.Frozen registries,
        java.util.concurrent.LinkedBlockingQueue<ClientboundSetEntityDataPacket> entityDatas,
        java.util.concurrent.LinkedBlockingQueue<ClientboundOpenScreenPacket> openScreens,
        java.util.concurrent.LinkedBlockingQueue<ClientboundOpenSignEditorPacket> signEditors,
        java.util.concurrent.LinkedBlockingQueue<ClientboundBlockEntityDataPacket> blockEntityDatas,
        java.util.concurrent.LinkedBlockingQueue<ClientboundContainerClosePacket> containerCloses,
        List<ClientboundLevelChunkWithLightPacket> receivedChunks,
        AtomicReference<CompletableFuture<ClientboundChunkBatchFinishedPacket>> activeBatchFinishedRef,
        java.util.concurrent.LinkedBlockingQueue<ClientboundSystemChatPacket> chats,
        CompletableFuture<Throwable> disconnectErr
    ) throws Exception {
        // 1. Give an enchanted, damaged, custom-named, unbreakable diamond sword in slot 36 (hotbar 0)
        //    and drop it so ZCraft encodes ItemComponents back via ClientboundSetEntityDataPacket.
        net.minecraft.world.item.ItemStack sword = new net.minecraft.world.item.ItemStack(
            net.minecraft.world.item.Items.DIAMOND_SWORD, 1
        );
        sword.set(net.minecraft.core.component.DataComponents.DAMAGE, 19);
        sword.set(net.minecraft.core.component.DataComponents.UNBREAKABLE, net.minecraft.util.Unit.INSTANCE);
        sword.set(
            net.minecraft.core.component.DataComponents.CUSTOM_NAME,
            net.minecraft.network.chat.Component.literal("Stormbringer")
        );
        var enchLookup = registries.lookupOrThrow(Registries.ENCHANTMENT);
        var sharpness = enchLookup.getOrThrow(net.minecraft.world.item.enchantment.Enchantments.SHARPNESS);
        var enchMutable = new net.minecraft.world.item.enchantment.ItemEnchantments.Mutable(
            net.minecraft.world.item.enchantment.ItemEnchantments.EMPTY
        );
        enchMutable.set(sharpness, 5);
        sword.set(net.minecraft.core.component.DataComponents.ENCHANTMENTS, enchMutable.toImmutable());

        conn.send(new ServerboundSetCreativeModeSlotPacket((short) 36, sword));
        conn.send(new ServerboundPunchPacket());
        conn.send(new ServerboundPlayerInputPacket(new net.minecraft.world.entity.player.Input(
            false, false, false, false, false, false, false
        )));
        conn.send(new ServerboundPlayerActionPacket(
            ServerboundPlayerActionPacket.Action.DROP_ITEM,
            BlockPos.ZERO,
            Direction.DOWN,
            21
        ));

        boolean sawDroppedSword = false;
        long deadline = System.currentTimeMillis() + 5000;
        while (System.currentTimeMillis() < deadline && !sawDroppedSword) {
            ClientboundSetEntityDataPacket ed = entityDatas.poll(500, TimeUnit.MILLISECONDS);
            if (ed == null) continue;
            for (var item : ed.packedItems()) {
                if (item.id() == 8 && item.value() instanceof net.minecraft.world.item.ItemStack dropped) {
                    String customName = dropped.get(net.minecraft.core.component.DataComponents.CUSTOM_NAME) != null
                        ? dropped.get(net.minecraft.core.component.DataComponents.CUSTOM_NAME).getString()
                        : "";
                    int dmg = dropped.getOrDefault(net.minecraft.core.component.DataComponents.DAMAGE, -1);
                    int sharpLvl = dropped
                        .getOrDefault(
                            net.minecraft.core.component.DataComponents.ENCHANTMENTS,
                            net.minecraft.world.item.enchantment.ItemEnchantments.EMPTY
                        )
                        .getLevel(sharpness);
                    if (customName.equals("Stormbringer") && dmg == 19 && sharpLvl == 5) {
                        sawDroppedSword = true;
                    }
                }
            }
        }
        if (!sawDroppedSword) {
            throw new AssertionError("Did not receive SetEntityData with dropped enchanted sword components");
        }
        System.out.println("[Play/Phase5] OK: DataComponentPatch + SynchedEntityData roundtripped via vanilla StreamCodecs");

        // 2. Place sign & chest in chunk (0, 0), edit sign with 2 non-empty + 2 empty lines, open & close chest
        BlockPos signPos = new BlockPos(2, -48, 0);
        BlockPos chestPos = new BlockPos(3, -48, 0);
        conn.send(new ServerboundChatCommandPacket("setblock 2 -48 0 minecraft:oak_sign"));
        awaitChat(chats, "oak_sign", 5000);
        conn.send(new ServerboundChatCommandPacket("setblock 3 -48 0 minecraft:chest"));
        awaitChat(chats, "chest", 5000);

        // Right-click sign -> OpenSignEditor -> SignUpdate -> BlockEntityData
        conn.send(new ServerboundUseItemOnPacket(
            net.minecraft.world.InteractionHand.MAIN_HAND,
            new net.minecraft.world.phys.BlockHitResult(
                new net.minecraft.world.phys.Vec3(2.5, -47.5, 0.5),
                Direction.UP,
                signPos,
                false
            ),
            22
        ));
        ClientboundOpenSignEditorPacket editorPkt = signEditors.poll(5, TimeUnit.SECONDS);
        if (editorPkt == null || !editorPkt.pos().equals(signPos)) {
            throw new AssertionError("Expected OpenSignEditor at " + signPos + ", got " + editorPkt);
        }
        conn.send(new ServerboundSignUpdatePacket(
            signPos,
            List.of("Hello", "MC 26.3", "", ""),
            net.minecraft.world.level.block.entity.SignTextSlot.FRONT
        ));
        ClientboundBlockEntityDataPacket bePkt = blockEntityDatas.poll(5, TimeUnit.SECONDS);
        if (bePkt == null || !bePkt.getPos().equals(signPos)) {
            throw new AssertionError("Expected BlockEntityData for sign at " + signPos);
        }
        var signOps = registries.createSerializationContext(net.minecraft.nbt.NbtOps.INSTANCE);
        var parsedFront = net.minecraft.world.level.block.entity.SignText.CODEC
            .parse(signOps, bePkt.getTag().getCompoundOrEmpty("front_text"))
            .getOrThrow(msg -> new AssertionError("SignText.CODEC failed: " + msg));
        if (!parsedFront.getMessages(false).get(0).getString().equals("Hello")
            || !parsedFront.getMessages(false).get(1).getString().equals("MC 26.3")) {
            throw new AssertionError("Sign lines mismatch after SignText.CODEC decode");
        }
        System.out.println("[Play/Phase5] OK: Sign OpenSignEditor -> SignUpdate -> BlockEntityData -> SignText.CODEC");

        // Right-click chest -> OpenScreen -> ContainerClose
        conn.send(new ServerboundUseItemOnPacket(
            net.minecraft.world.InteractionHand.MAIN_HAND,
            new net.minecraft.world.phys.BlockHitResult(
                new net.minecraft.world.phys.Vec3(3.5, -47.5, 0.5),
                Direction.UP,
                chestPos,
                false
            ),
            23
        ));
        ClientboundOpenScreenPacket screenPkt = openScreens.poll(5, TimeUnit.SECONDS);
        if (screenPkt == null) {
            throw new AssertionError("Expected OpenScreen for chest");
        }
        conn.send(new ServerboundContainerClosePacket(screenPkt.getContainerId()));
        // Paper `doCloseContainer`: client-initiated close is not echoed back with
        // ClientboundContainerClosePacket. Verify no stray close packet arrives.
        ClientboundContainerClosePacket closedPkt = containerCloses.poll(200, TimeUnit.MILLISECONDS);
        if (closedPkt != null) {
            throw new AssertionError("Unexpected ContainerClose echo for client-initiated close: " + closedPkt.getContainerId());
        }
        System.out.println("[Play/Phase5] OK: Chest OpenScreen -> client close (no echo)");

        // 3. Teleport away and back so ZCraft streams chunk (0, 0) WITH Sign & Chest BlockEntityInfo!
        receivedChunks.clear();
        CompletableFuture<ClientboundChunkBatchFinishedPacket> farBatch = new CompletableFuture<>();
        activeBatchFinishedRef.set(farBatch);
        conn.send(new ServerboundChatCommandPacket("tp 80.5 -48 0.5"));
        awaitChat(chats, "Teleported", 5000);
        farBatch.get(5, TimeUnit.SECONDS);

        receivedChunks.clear();
        CompletableFuture<ClientboundChunkBatchFinishedPacket> backBatch = new CompletableFuture<>();
        activeBatchFinishedRef.set(backBatch);
        conn.send(new ServerboundChatCommandPacket("tp 0.5 -48 0.5"));
        awaitChat(chats, "Teleported", 5000);
        backBatch.get(5, TimeUnit.SECONDS);

        ClientboundLevelChunkWithLightPacket reloaded0 = receivedChunks.stream()
            .filter(c -> c.x() == 0 && c.z() == 0)
            .findFirst()
            .orElseThrow(() -> new AssertionError("Missing reloaded chunk (0, 0)"));
        AtomicInteger seenBeCount = new AtomicInteger();
        reloaded0.chunkData().forEachBlockEntityTag(0, 0, (pos, type, tag) -> {
            seenBeCount.incrementAndGet();
            if (pos.equals(signPos)) {
                if (tag == null) {
                    throw new AssertionError("Sign block entity tag in chunk packet was null");
                }
                net.minecraft.world.level.block.entity.SignText.CODEC
                    .parse(signOps, tag.getCompoundOrEmpty("front_text"))
                    .getOrThrow(msg -> new AssertionError("Chunk SignText.CODEC failed: " + msg));
            }
        });
        if (seenBeCount.get() < 2) {
            throw new AssertionError("Expected >= 2 block entities in chunk (0, 0), got " + seenBeCount.get());
        }
        if (disconnectErr.isDone()) {
            throw new AssertionError("Unexpected disconnect/packet error", disconnectErr.get());
        }
        System.out.println("[Play/Phase5] OK: Reloaded chunk (0, 0) decoded " + seenBeCount.get()
            + " BlockEntityInfo tags cleanly via vanilla ClientboundLevelChunkPacketData");
    }

    /**
     * Phase 6 protocol & End Dragon regression against real MC 26.3 StreamCodecs:
     * - SkyLight data in VanillaOverworldPipeline chunk packet
     * - Villager spawn with SynchedEntityData DATA_VILLAGER_DATA = 19
     * - Enderman anger + water teleport -> ClientboundLevelParticlesPacket (48)
     * - Dimension transfer to minecraft:the_end -> 16-section End chunks, BossEvent (9),
     *   Ender Dragon DATA_DRAGON_PHASE = 16, and End Crystal attack -> ClientboundExplodePacket (36)
     */
    private static void runPhase6Scenario(
        Connection conn,
        PalettedContainerFactory palFactory,
        ClientboundLevelChunkWithLightPacket chunk0,
        java.util.concurrent.LinkedBlockingQueue<ClientboundSetEntityDataPacket> entityDatas,
        java.util.concurrent.LinkedBlockingQueue<ClientboundAddEntityPacket> addEntities,
        java.util.concurrent.LinkedBlockingQueue<ClientboundBossEventPacket> bossEvents,
        java.util.concurrent.LinkedBlockingQueue<ClientboundExplodePacket> explodes,
        java.util.concurrent.LinkedBlockingQueue<ClientboundLevelParticlesPacket> particles,
        java.util.concurrent.LinkedBlockingQueue<ClientboundLightUpdatePacket> lightUpdates,
        List<ClientboundLevelChunkWithLightPacket> receivedChunks,
        AtomicReference<CompletableFuture<ClientboundChunkBatchFinishedPacket>> activeBatchFinishedRef,
        CompletableFuture<ClientboundRespawnPacket> respawnFut,
        java.util.concurrent.LinkedBlockingQueue<ClientboundSystemChatPacket> chats,
        CompletableFuture<Throwable> disconnectErr
    ) throws Exception {
        // 1. Verify Overworld chunk carries Starlight sky light updates
        if (chunk0.lightData().skyUpdates().isEmpty()) {
            throw new AssertionError("Expected non-empty SkyLight updates in Overworld chunk (0, 0)");
        }

        // 2. Summon Villager -> verify DATA_VILLAGER_DATA = 19 decodes cleanly
        entityDatas.clear();
        conn.send(new ServerboundChatCommandPacket("summon villager"));
        awaitChat(chats, "villager", 5000);
        ClientboundSetEntityDataPacket villagerMeta = null;
        long deadline = System.currentTimeMillis() + 5000;
        while (System.currentTimeMillis() < deadline) {
            ClientboundSetEntityDataPacket pkt = entityDatas.poll(200, TimeUnit.MILLISECONDS);
            if (pkt != null && pkt.packedItems().stream().anyMatch(item -> item.id() == 19)) {
                villagerMeta = pkt;
                break;
            }
        }
        if (villagerMeta == null) {
            throw new AssertionError("Did not receive ClientboundSetEntityDataPacket with Villager DATA_VILLAGER_DATA (19)");
        }

        // 3. Summon Enderman in water & anger it via melee attack -> triggers ClientboundLevelParticlesPacket (48)
        particles.clear();
        addEntities.clear();
        conn.send(new ServerboundChatCommandPacket("setblock 2 80 2 minecraft:water"));
        awaitChat(chats, "water", 5000);
        conn.send(new ServerboundChatCommandPacket("tp 2.5 80 2.5"));
        awaitChat(chats, "Teleported", 5000);
        conn.send(new ServerboundChatCommandPacket("summon enderman"));
        awaitChat(chats, "enderman", 5000);
        int endermanId = -1;
        deadline = System.currentTimeMillis() + 5000;
        while (System.currentTimeMillis() < deadline) {
            ClientboundAddEntityPacket add = addEntities.poll(200, TimeUnit.MILLISECONDS);
            if (add != null && BuiltInRegistries.ENTITY_TYPE.getKey(add.getType()).toString().equals("minecraft:enderman")) {
                endermanId = add.getId();
                break;
            }
        }
        if (endermanId < 0) {
            throw new AssertionError("Did not receive AddEntity for summoned Enderman");
        }
        conn.send(new ServerboundAttackPacket(endermanId));
        ClientboundLevelParticlesPacket portalPkt = particles.poll(5, TimeUnit.SECONDS);
        if (portalPkt == null) {
            throw new AssertionError("Did not receive ClientboundLevelParticlesPacket (48) after Enderman water teleport");
        }

        // 4. Enter The End -> decode 16-section End chunks, BossEvent (9), Dragon + Crystals, and explode a crystal!
        receivedChunks.clear();
        addEntities.clear();
        bossEvents.clear();
        explodes.clear();
        CompletableFuture<ClientboundChunkBatchFinishedPacket> endBatchFut = new CompletableFuture<>();
        activeBatchFinishedRef.set(endBatchFut);
        conn.send(new ServerboundChatCommandPacket("tp minecraft:the_end 0 65 0"));
        ClientboundRespawnPacket endRespawn = respawnFut.get(5, TimeUnit.SECONDS);
        String endDim = endRespawn.commonPlayerSpawnInfo().dimension().identifier().toString();
        if (!endDim.equals("minecraft:the_end")) {
            throw new AssertionError("Expected minecraft:the_end, got " + endDim);
        }
        endBatchFut.get(5, TimeUnit.SECONDS);
        ClientboundLevelChunkWithLightPacket endChunk0 = receivedChunks.stream()
            .filter(c -> c.x() == 0 && c.z() == 0)
            .findFirst()
            .orElseThrow(() -> new AssertionError("Missing End chunk (0, 0)"));
        FriendlyByteBuf endBuf = endChunk0.chunkData().getReadBuffer();
        for (int i = 0; i < 16; i++) {
            new LevelChunkSection(palFactory).read(endBuf);
        }
        if (endBuf.readableBytes() != 0) {
            throw new AssertionError("Trailing bytes in End chunk buffer: " + endBuf.readableBytes());
        }

        ClientboundBossEventPacket bossPkt = bossEvents.poll(5, TimeUnit.SECONDS);
        if (bossPkt == null) {
            throw new AssertionError("Did not receive ClientboundBossEventPacket (9) in The End");
        }
        ClientboundAddEntityPacket crystalAdd = null;
        deadline = System.currentTimeMillis() + 5000;
        while (System.currentTimeMillis() < deadline) {
            ClientboundAddEntityPacket add = addEntities.poll(200, TimeUnit.MILLISECONDS);
            if (add != null && BuiltInRegistries.ENTITY_TYPE.getKey(add.getType()).toString().equals("minecraft:end_crystal")) {
                crystalAdd = add;
                break;
            }
        }
        if (crystalAdd == null) {
            throw new AssertionError("Did not receive AddEntity for End Crystal in The End");
        }
        // Teleport right next to the crystal and attack it -> triggers ClientboundExplodePacket (36)!
        conn.send(new ServerboundChatCommandPacket(String.format(
            java.util.Locale.ROOT,
            "tp %.2f %.2f %.2f",
            crystalAdd.getX() + 1.5,
            crystalAdd.getY(),
            crystalAdd.getZ()
        )));
        awaitChat(chats, "Teleported", 5000);
        conn.send(new ServerboundAttackPacket(crystalAdd.getId()));
        ClientboundExplodePacket explodePkt = explodes.poll(5, TimeUnit.SECONDS);
        if (explodePkt == null) {
            throw new AssertionError("Did not receive ClientboundExplodePacket (36) after attacking End Crystal");
        }
        if (disconnectErr.isDone()) {
            throw new AssertionError("Unexpected disconnect/packet error in Phase 6", disconnectErr.get());
        }
        System.out.println("[Play/Phase6] OK: SkyLight=" + chunk0.lightData().skyUpdates().size()
            + ", VillagerData(19), PortalParticles(48)=" + BuiltInRegistries.PARTICLE_TYPE.getKey(portalPkt.particle().getType())
            + ", EndBossEvent(9), CrystalExplode(36) radius=" + explodePkt.radius()
            + ", lightUpdates=" + lightUpdates.size());
    }

    private static void compareEndPortal(
        Connection conn,
        ClientboundLoginPacket login,
        ClientboundPlayerPositionPacket initialPosition,
        java.util.concurrent.LinkedBlockingQueue<ClientboundBlockUpdatePacket> updates,
        java.util.concurrent.LinkedBlockingQueue<ClientboundBlockChangedAckPacket> acks,
        CompletableFuture<ClientboundRespawnPacket> respawn,
        CompletableFuture<ClientboundPlayerPositionPacket> arrival
    ) throws Exception {
        if (login.commonPlayerSpawnInfo().gameType() != net.minecraft.world.level.GameType.SURVIVAL) {
            throw new AssertionError("Portal comparison requires Survival mode");
        }
        var start = initialPosition.change();
        if (!start.position().equals(new Vec3(3.5, -46.0, 3.5))) {
            throw new AssertionError("Wrong portal fixture position: " + start.position());
        }
        conn.send(new net.minecraft.network.protocol.game.ServerboundPlayerLoadedPacket());
        var frames = new ArrayList<BlockPos>();
        for (int k = 2; k <= 4; k++) {
            frames.add(new BlockPos(k, -48, 1));
            frames.add(new BlockPos(k, -48, 5));
            frames.add(new BlockPos(1, -48, k));
            frames.add(new BlockPos(5, -48, k));
        }
        var frameStates = new ArrayList<Integer>();
        int sequence = 100;
        for (BlockPos frame : frames) {
            conn.send(new ServerboundUseItemOnPacket(net.minecraft.world.InteractionHand.MAIN_HAND,
                new BlockHitResult(new Vec3(frame.getX() + 0.5, frame.getY() + 0.8125, frame.getZ() + 0.5),
                    Direction.UP, frame, false), sequence));
            var state = awaitBlockUpdate(updates, frame, 5000).getBlockState();
            if (!state.is(Blocks.END_PORTAL_FRAME)
                    || !state.getValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.EYE)) {
                throw new AssertionError("Frame was not filled at " + frame + ": " + state);
            }
            frameStates.add(net.minecraft.world.level.block.Block.getId(state));
            awaitAck(acks, sequence++, 5000);
        }

        Map<BlockPos, Integer> portalStates = new HashMap<>();
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
        while (portalStates.size() < 9 && System.nanoTime() < deadline) {
            var update = updates.poll(100, TimeUnit.MILLISECONDS);
            if (update == null) continue;
            var pos = update.getPos();
            if (pos.getY() == -48 && pos.getX() >= 2 && pos.getX() <= 4
                    && pos.getZ() >= 2 && pos.getZ() <= 4 && update.getBlockState().is(Blocks.END_PORTAL)) {
                portalStates.put(pos, net.minecraft.world.level.block.Block.getId(update.getBlockState()));
            }
        }
        if (portalStates.size() != 9) {
            throw new AssertionError("Expected nine portal block updates, got " + portalStates);
        }
        var orderedPortalStates = new ArrayList<Integer>();
        for (int x = 2; x <= 4; x++) {
            for (int z = 2; z <= 4; z++) orderedPortalStates.add(portalStates.get(new BlockPos(x, -48, z)));
        }
        // Step off the fixture pedestal and fall into the activated portal. Vanilla/Paper accept at most
        // one position packet per tick and reset that flag on ClientTickEnd (sent at the end of each tick).
        double[][] steps = {{4.5, -46.0, 3.5}, {4.5, -47.0, 3.5}, {4.5, -48.0, 3.5}};
        for (double[] step : steps) {
            conn.send(new ServerboundMovePlayerPacket.Pos(step[0], step[1], step[2], false, false));
            conn.send(net.minecraft.network.protocol.game.ServerboundClientTickEndPacket.INSTANCE);
            Thread.sleep(100);
        }
        var target = respawn.get(45, TimeUnit.SECONDS).commonPlayerSpawnInfo();
        var landing = arrival.get(15, TimeUnit.SECONDS).change().position();
        var dimension = target.dimension().identifier().toString();
        if (!dimension.equals("minecraft:the_end") || target.gameType() != net.minecraft.world.level.GameType.SURVIVAL) {
            throw new AssertionError("Expected to arrive in the End in Survival: " + target);
        }
        System.out.println("ZCRAFT_PORTAL_SNAPSHOT " + new com.google.gson.Gson().toJson(Map.of(
            "frames", frameStates, "portal", orderedPortalStates, "dimension", dimension,
            "landing", new double[]{landing.x, landing.y, landing.z}
        )));
        conn.disconnect(net.minecraft.network.chat.Component.literal("Portal comparison complete"));
    }

    private static void runFullPlaySession(String host, int port, String playerName, java.nio.file.Path dataDir, String expectedFloor, String scenario, EventLoopGroupHolder eventLoop) throws Exception {
        Connection conn = Connection.connectToServer(new InetSocketAddress(host, port), eventLoop, null);

        CompletableFuture<Void> loginFinishedFut = new CompletableFuture<>();
        CompletableFuture<Void> configFinishedFut = new CompletableFuture<>();
        CompletableFuture<ClientboundLoginPacket> playLoginFut = new CompletableFuture<>();
        CompletableFuture<ClientboundSetDefaultSpawnPositionPacket> defaultSpawnFut = new CompletableFuture<>();
        CompletableFuture<ClientboundPlayerPositionPacket> playerPosFut = new CompletableFuture<>();
        CompletableFuture<ClientboundGameEventPacket> gameEventFut = new CompletableFuture<>();
        CompletableFuture<ClientboundSetChunkCacheCenterPacket> chunkCenterFut = new CompletableFuture<>();
        CompletableFuture<ClientboundChunkBatchFinishedPacket> chunkBatchFinishedFut = new CompletableFuture<>();
        CompletableFuture<ClientboundCommandsPacket> commandsFut = new CompletableFuture<>();
        CompletableFuture<ClientboundContainerSetContentPacket> inventoryFut = new CompletableFuture<>();
        CompletableFuture<ClientboundSetTimePacket> timeFut = new CompletableFuture<>();
        CompletableFuture<ClientboundPlayerInfoUpdatePacket> playerInfoFut = new CompletableFuture<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundBlockUpdatePacket> blockUpdates = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundBlockChangedAckPacket> blockAcks = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundSystemChatPacket> chats = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundSetEntityDataPacket> entityDatas = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundOpenScreenPacket> openScreens = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundOpenSignEditorPacket> signEditors = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundBlockEntityDataPacket> blockEntityDatas = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundContainerClosePacket> containerCloses = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundAddEntityPacket> addEntities = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundBossEventPacket> bossEvents = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundExplodePacket> explodes = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundLevelParticlesPacket> particles = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundLightUpdatePacket> lightUpdates = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundBundlePacket> bundles = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundMoveEntityPacket> moveEntities = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundEntityPositionSyncPacket> posSyncs = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundRemoveEntitiesPacket> removeEntities = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundPlayerInfoUpdatePacket> playerInfos = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundContainerSetSlotPacket> slotUpdates = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundContainerSetContentPacket> contentUpdates = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.LinkedBlockingQueue<ClientboundUpdateAttributesPacket> attrUpdates = new java.util.concurrent.LinkedBlockingQueue<>();
        CompletableFuture<ClientboundPlayerAbilitiesPacket> abilitiesFut = new CompletableFuture<>();
        CompletableFuture<ClientboundRespawnPacket> respawnFut = new CompletableFuture<>();
        CompletableFuture<ClientboundPlayerPositionPacket> portalArrival = new CompletableFuture<>();
        var remotePosition = new CompletableFuture<Void>();
        var remoteChunk = new CompletableFuture<Boolean>();
        boolean paperMovement = scenario.equals("paper_movement");
        boolean movementParity = paperMovement || scenario.equals("movement_parity");
        var vehicleCorrections = new java.util.concurrent.LinkedBlockingQueue<net.minecraft.world.phys.Vec3>();
        var corrections = new java.util.concurrent.LinkedBlockingQueue<ClientboundPlayerPositionPacket>();
        boolean portalParity = scenario.equals("end_portal_parity");
        AtomicReference<CompletableFuture<ClientboundChunkBatchFinishedPacket>> activeBatchFinishedRef =
            new AtomicReference<>(chunkBatchFinishedFut);
        CompletableFuture<Throwable> disconnectErr = new CompletableFuture<>();

        Map<ResourceKey<? extends Registry<?>>, List<RegistrySynchronization.PackedRegistryEntry>> syncedEntries = new ConcurrentHashMap<>();
        Map<ResourceKey<? extends Registry<?>>, net.minecraft.tags.TagNetworkSerialization.NetworkPayload> syncedTags = new ConcurrentHashMap<>();
        Set<Identifier> enabledFeatures = Collections.synchronizedSet(new HashSet<>());
        List<ClientboundLevelChunkWithLightPacket> receivedChunks = Collections.synchronizedList(new ArrayList<>());
        AtomicReference<RegistryAccess.Frozen> frozenRegistriesRef = new AtomicReference<>();
        AtomicInteger totalPlayPackets = new AtomicInteger();
        AtomicInteger horizontalImpulses = new AtomicInteger();
        AtomicReference<Float> latestHealth = new AtomicReference<>(20.0f);

        net.minecraft.server.packs.PackResources fakePack = (net.minecraft.server.packs.PackResources) Proxy.newProxyInstance(
            net.minecraft.server.packs.PackResources.class.getClassLoader(),
            new Class<?>[]{net.minecraft.server.packs.PackResources.class},
            (p, m, a) -> switch (m.getName()) {
                case "packId" -> "vanilla";
                case "knownPackInfo" -> java.util.Optional.of(new net.minecraft.server.packs.repository.KnownPack("minecraft", "core", SharedConstants.getCurrentVersion().id()));
                default -> null;
            }
        );
        // ResourceProvider pointing directly at vanilla MC 26.3's `data/` directory so Mojang's
        // RegistryDataLoader resolves every known-pack registry entry sent by ZCraft!
        net.minecraft.server.packs.resources.ResourceProvider resourceProvider = (id) -> {
            java.nio.file.Path file = dataDir.resolve(id.getNamespace()).resolve(id.getPath());
            if (!java.nio.file.Files.isRegularFile(file)) {
                return java.util.Optional.empty();
            }
            return java.util.Optional.of(new net.minecraft.server.packs.resources.Resource(
                fakePack,
                () -> java.nio.file.Files.newInputStream(file)
            ));
        };

        // Play listener via dynamic proxy: intercepts all 100+ ClientGamePacketListener methods cleanly
        ClientGamePacketListener playListener = (ClientGamePacketListener) Proxy.newProxyInstance(
            ClientGamePacketListener.class.getClassLoader(),
            new Class<?>[]{ClientGamePacketListener.class},
            new InvocationHandler() {
                @Override
                public Object invoke(Object proxy, Method method, Object[] mArgs) {
                    String name = method.getName();
                    if (name.equals("isAcceptingMessages")) {
                        return conn.isConnected();
                    }
                    if (name.equals("protocol")) {
                        return net.minecraft.network.ConnectionProtocol.PLAY;
                    }
                    if (name.equals("flow")) {
                        return net.minecraft.network.protocol.PacketFlow.CLIENTBOUND;
                    }
                    if (name.equals("onDisconnect")) {
                        DisconnectionDetails details = (DisconnectionDetails) mArgs[0];
                        System.err.println("[Play] onDisconnect: " + details.reason().getString());
                        disconnectErr.complete(new RuntimeException("Play disconnected: " + details.reason().getString()));
                        return null;
                    }
                    if (name.equals("onPacketError")) {
                        System.err.println("[Play] onPacketError: " + mArgs[0] + " -> " + mArgs[1]);
                        Throwable err = (Throwable) mArgs[1];
                        err.printStackTrace(System.err);
                        disconnectErr.complete(err);
                        return null;
                    }
                    if (name.equals("shouldHandleMessage")) {
                        return Boolean.TRUE;
                    }
                    if (mArgs != null && mArgs.length == 1 && mArgs[0] instanceof Packet<?> pkt) {
                        System.out.println("[Play] recv: " + pkt.getClass().getSimpleName());
                        totalPlayPackets.incrementAndGet();
                        if (pkt instanceof ClientboundLoginPacket p) playLoginFut.complete(p);
                        else if (pkt instanceof ClientboundSetDefaultSpawnPositionPacket p) defaultSpawnFut.complete(p);
                        else if (pkt instanceof ClientboundPlayerPositionPacket p) {
                            playerPosFut.complete(p);
                            var move = p.change();
                            var pos = move.position();
                            conn.send(new net.minecraft.network.protocol.game.ServerboundAcceptTeleportationPacket(
                                p.id(), pos.x, pos.y, pos.z, move.yRot(), move.xRot()));
                            if (paperMovement && pos.distanceToSqr(4104.5, 80, 8.5) < 1.e-10) remotePosition.complete(null);
                            if (movementParity) corrections.add(p);
                            if (portalParity && respawnFut.isDone()) portalArrival.complete(p);
                        }
                        else if (movementParity && pkt instanceof net.minecraft.network.protocol.game.ClientboundSetHealthPacket p) {
                            latestHealth.set(p.getHealth());
                        }
                        else if (movementParity && pkt instanceof net.minecraft.network.protocol.game.ClientboundSetEntityMotionPacket p
                                && playLoginFut.isDone() && p.id() == playLoginFut.join().playerId()
                                && p.movement().horizontalDistanceSqr() > 1.e-10) {
                            horizontalImpulses.incrementAndGet();
                        }
                        else if (paperMovement && pkt instanceof net.minecraft.network.protocol.game.ClientboundMoveVehiclePacket p) {
                            vehicleCorrections.add(p.movingTo().position());
                        }
                        else if (pkt instanceof ClientboundGameEventPacket p) gameEventFut.complete(p);
                        else if (pkt instanceof ClientboundSetChunkCacheCenterPacket p) chunkCenterFut.complete(p);
                        else if (pkt instanceof ClientboundLevelChunkWithLightPacket p) {
                            if (paperMovement && p.x() == 256 && p.z() == 0) remoteChunk.complete(remotePosition.isDone());
                            receivedChunks.add(p);
                        }
                        else if (pkt instanceof ClientboundChunkBatchFinishedPacket p) {
                            if (portalParity || movementParity) conn.send(new net.minecraft.network.protocol.game.ServerboundChunkBatchReceivedPacket(10.0F));
                            activeBatchFinishedRef.get().complete(p);
                        }
                        else if (pkt instanceof ClientboundRespawnPacket p) respawnFut.complete(p);
                        else if (pkt instanceof ClientboundCommandsPacket p) commandsFut.complete(p);
                        else if (pkt instanceof ClientboundContainerSetContentPacket p) {
                            inventoryFut.complete(p);
                            contentUpdates.add(p);
                        }
                        else if (pkt instanceof ClientboundContainerSetSlotPacket p) slotUpdates.add(p);
                        else if (pkt instanceof ClientboundSetTimePacket p) timeFut.complete(p);
                        else if (pkt instanceof ClientboundPlayerInfoUpdatePacket p) {
                            playerInfoFut.complete(p);
                            playerInfos.add(p);
                        }
                        else if (pkt instanceof ClientboundUpdateAttributesPacket p) attrUpdates.add(p);
                        else if (pkt instanceof ClientboundBlockUpdatePacket p) blockUpdates.add(p);
                        else if (portalParity && pkt instanceof net.minecraft.network.protocol.game.ClientboundSectionBlocksUpdatePacket p) {
                            p.runUpdates((pos, state) -> blockUpdates.add(new ClientboundBlockUpdatePacket(pos.immutable(), state)));
                        }
                        else if (pkt instanceof ClientboundBlockChangedAckPacket p) blockAcks.add(p);
                        else if (pkt instanceof ClientboundSystemChatPacket p) chats.add(p);
                        else if (pkt instanceof ClientboundSetEntityDataPacket p) entityDatas.add(p);
                        else if (pkt instanceof ClientboundOpenScreenPacket p) openScreens.add(p);
                        else if (pkt instanceof ClientboundOpenSignEditorPacket p) signEditors.add(p);
                        else if (pkt instanceof ClientboundBlockEntityDataPacket p) blockEntityDatas.add(p);
                        else if (pkt instanceof ClientboundContainerClosePacket p) containerCloses.add(p);
                        else if (pkt instanceof ClientboundAddEntityPacket p) addEntities.add(p);
                        else if (pkt instanceof ClientboundBossEventPacket p) bossEvents.add(p);
                        else if (pkt instanceof ClientboundExplodePacket p) explodes.add(p);
                        else if (pkt instanceof ClientboundLevelParticlesPacket p) particles.add(p);
                        else if (pkt instanceof ClientboundLightUpdatePacket p) lightUpdates.add(p);
                        else if (pkt instanceof ClientboundBundlePacket p) {
                            bundles.add(p);
                            for (Packet<? super ClientGamePacketListener> sub : p.subPackets()) {
                                ((Packet) sub).handle((ClientGamePacketListener) proxy);
                            }
                        }
                        else if (pkt instanceof ClientboundMoveEntityPacket p) moveEntities.add(p);
                        else if (pkt instanceof ClientboundEntityPositionSyncPacket p) posSyncs.add(p);
                        else if (pkt instanceof ClientboundRemoveEntitiesPacket p) removeEntities.add(p);
                        else if (pkt instanceof ClientboundPlayerAbilitiesPacket p) abilitiesFut.complete(p);
                        else if (pkt instanceof ClientboundBlockEventPacket) { /* decoded by vanilla StreamCodec */ }
                        else if (pkt instanceof ClientboundKeepAlivePacket p) conn.send(new ServerboundKeepAlivePacket(p.getId()));
                        else if (pkt instanceof ClientboundDisconnectPacket p) {
                            disconnectErr.complete(new RuntimeException("Server kicked in Play: " + p.reason().getString()));
                        }
                    }
                    return null;
                }
            }
        );

        ClientConfigurationPacketListener configListener = (ClientConfigurationPacketListener) Proxy.newProxyInstance(
            ClientConfigurationPacketListener.class.getClassLoader(),
            new Class<?>[]{ClientConfigurationPacketListener.class},
            new InvocationHandler() {
                @Override
                public Object invoke(Object proxy, Method method, Object[] mArgs) {
                    String name = method.getName();
                    if (name.equals("isAcceptingMessages")) return conn.isConnected();
                    if (name.equals("protocol")) return net.minecraft.network.ConnectionProtocol.CONFIGURATION;
                    if (name.equals("flow")) return net.minecraft.network.protocol.PacketFlow.CLIENTBOUND;
                    if (name.equals("shouldHandleMessage")) return Boolean.TRUE;
                    if (name.equals("onDisconnect")) {
                        DisconnectionDetails details = (DisconnectionDetails) mArgs[0];
                        RuntimeException ex = new RuntimeException("Config disconnected: " + details.reason().getString());
                        configFinishedFut.completeExceptionally(ex);
                        disconnectErr.complete(ex);
                        return null;
                    }
                    if (mArgs != null && mArgs.length == 1 && mArgs[0] instanceof Packet<?> pkt) {
                        if (pkt instanceof ClientboundCustomPayloadPacket) {
                            // Brand payload
                        } else if (pkt instanceof ClientboundUpdateEnabledFeaturesPacket p) {
                            enabledFeatures.addAll(p.features());
                        } else if (pkt instanceof ClientboundSelectKnownPacks p) {
                            conn.send(new ServerboundSelectKnownPacks(p.knownPacks()));
                        } else if (pkt instanceof ClientboundRegistryDataPacket p) {
                            syncedEntries.put(p.registry(), p.entries());
                        } else if (pkt instanceof ClientboundUpdateTagsPacket p) {
                            syncedTags.putAll(p.tags());
                        } else if (pkt instanceof ClientboundFinishConfigurationPacket) {
                            configFinishedFut.complete(null);
                        } else if (pkt instanceof ClientboundKeepAlivePacket p) {
                            conn.send(new ServerboundKeepAlivePacket(p.getId()));
                        } else if (pkt instanceof ClientboundDisconnectPacket p) {
                            configFinishedFut.completeExceptionally(new RuntimeException("Config kick: " + p.reason().getString()));
                        }
                    }
                    return null;
                }
            }
        );

        ClientLoginPacketListener loginListener = new ClientLoginPacketListener() {
            @Override
            public void handleHello(net.minecraft.network.protocol.login.ClientboundHelloPacket pkt) {
                loginFinishedFut.completeExceptionally(new UnsupportedOperationException("Unexpected online-mode hello"));
            }

            @Override
            public void handleLoginFinished(ClientboundLoginFinishedPacket pkt) {
                loginFinishedFut.complete(null);
            }

            @Override
            public void handleDisconnect(ClientboundLoginDisconnectPacket pkt) {
                loginFinishedFut.completeExceptionally(new RuntimeException("Login disconnect: " + pkt.reason().getString()));
            }

            @Override
            public void handleCompression(ClientboundLoginCompressionPacket pkt) {
                conn.setupCompression(pkt.getCompressionThreshold(), false);
            }

            @Override
            public void handleCustomQuery(net.minecraft.network.protocol.login.ClientboundCustomQueryPacket pkt) {}

            @Override
            public void handleRequestCookie(net.minecraft.network.protocol.cookie.ClientboundCookieRequestPacket pkt) {}

            @Override
            public void onDisconnect(DisconnectionDetails details) {
                if (!loginFinishedFut.isDone()) {
                    loginFinishedFut.completeExceptionally(new RuntimeException("Login disconnected: " + details.reason().getString()));
                }
            }

            @Override
            public boolean isAcceptingMessages() {
                return conn.isConnected();
            }
        };

        conn.initiateServerboundPlayConnection(host, port, loginListener);
        conn.send(new ServerboundHelloPacket(playerName, UUID.randomUUID()));

        loginFinishedFut.get(5, TimeUnit.SECONDS);
        // The first configuration packet can require an immediate KnownPacks reply.
        // Finish both codec switches before Netty processes that response.
        connectionEventLoop(conn).submit(() -> {
            conn.setupInboundProtocol(ConfigurationProtocols.CLIENTBOUND, configListener);
            conn.send(ServerboundLoginAcknowledgedPacket.INSTANCE);
            conn.setupOutboundProtocol(ConfigurationProtocols.SERVERBOUND);
        }).sync();
        System.out.println("[Login] OK (compression + LoginFinished + LoginAcknowledged decoded by vanilla Netty)");

        configFinishedFut.get(10, TimeUnit.SECONDS);
        int appliedStaticTagRegistries = 0;
        for (Map.Entry<ResourceKey<? extends Registry<?>>, net.minecraft.tags.TagNetworkSerialization.NetworkPayload> tagEntry
            : syncedTags.entrySet()) {
            if (syncedEntries.containsKey(tagEntry.getKey()) || tagEntry.getValue().isEmpty()) {
                continue;
            }
            Registry<?> staticRegistry = BuiltInRegistries.REGISTRY.getValue(tagEntry.getKey().identifier());
            if (staticRegistry instanceof net.minecraft.core.WritableRegistry<?> writable) {
                applyServerTags(writable, tagEntry.getValue());
                appliedStaticTagRegistries++;
            }
        }
        Map<ResourceKey<? extends Registry<?>>, RegistryDataLoader.NetworkedRegistryData> syncedRegistries = new HashMap<>();
        syncedEntries.forEach((k, v) -> syncedRegistries.put(
            k,
            new RegistryDataLoader.NetworkedRegistryData(
                v,
                syncedTags.getOrDefault(k, net.minecraft.tags.TagNetworkSerialization.NetworkPayload.EMPTY)
            )
        ));
        RegistryAccess.Frozen staticRegs = RegistryAccess.fromRegistryOfRegistries(BuiltInRegistries.REGISTRY);
        List<HolderLookup.RegistryLookup<?>> context = new ArrayList<>();
        staticRegs.registries().forEach(e -> context.add(wrapWithLenientTags(e.value())));
        RegistryAccess.Frozen dynamicRegs = RegistryDataLoader.load(
            syncedRegistries,
            resourceProvider,
            context,
            RegistryDataLoader.SYNCHRONIZED_REGISTRIES,
            Runnable::run
        ).join();

        Map<ResourceKey<? extends Registry<?>>, Registry<?>> combined = new HashMap<>();
        staticRegs.registries().forEach(e -> combined.put(e.key(), e.value()));
        dynamicRegs.registries().forEach(e -> combined.put(e.key(), e.value()));
        RegistryAccess.Frozen fullAccess = new RegistryAccess.ImmutableRegistryAccess(combined).freeze();
        frozenRegistriesRef.set(fullAccess);
        BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(fullAccess)
            .forEach(net.minecraft.core.component.DataComponentInitializers.PendingComponents::apply);

        var decorator = RegistryFriendlyByteBuf.decorator(fullAccess);
        var playInbound = GameProtocols.CLIENTBOUND_TEMPLATE.bind(decorator);
        var playOutbound = GameProtocols.SERVERBOUND_TEMPLATE.bind(decorator, new GameProtocols.Context() {
            @Override
            public boolean hasInfiniteMaterials() { return true; }
            @Override
            public boolean canUseCommandBlocks() { return true; }
        });
        // Send FinishConfiguration and swap both directions to Play in one channel event-loop task.
        // Otherwise a fast server (e.g. ZCraft) can send ClientboundPlayerPositionPacket while the outbound
        // pipeline is still unconfigured, dropping the client's ServerboundAcceptTeleportationPacket reply.
        connectionEventLoop(conn).execute(() -> {
            conn.send(ServerboundFinishConfigurationPacket.INSTANCE);
            conn.setupInboundProtocol(playInbound, playListener);
            conn.setupOutboundProtocol(playOutbound);
        });
        System.out.println("[Configuration] OK: enabledFeatures=" + enabledFeatures + ", syncedRegistries=" + syncedEntries.size()
            + ", tagRegistries=" + syncedTags.size() + ", staticTagRegistries=" + appliedStaticTagRegistries);
        if (!enabledFeatures.contains(Identifier.withDefaultNamespace("vanilla"))) {
            throw new AssertionError("Missing minecraft:vanilla enabled feature");
        }
        if (syncedEntries.size() < 25) {
            throw new AssertionError("Expected synchronized registries, got " + syncedEntries.size());
        }

        // Verify all initial Play join packets decoded cleanly by vanilla StreamCodecs!
        ClientboundLoginPacket loginPkt;
        try {
            loginPkt = playLoginFut.get(3, TimeUnit.SECONDS);
        } catch (java.util.concurrent.TimeoutException te) {
            conn.handleDisconnection();
            throw new AssertionError("Timed out waiting for PlayLogin! connected=" + conn.isConnected()
                + " disconnection=" + conn.getDisconnectionDetails()
                + " totalPlayPackets=" + totalPlayPackets.get(), te);
        }
        if (portalParity || movementParity) {
            // ZCraft uses the vanilla batched chunk sender, while Paper's Moonrise chunk loader sends
            // chunks directly without ChunkBatchStart/Finished; accept either signal that initial chunks arrived.
            long chunkDeadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(45);
            while (receivedChunks.isEmpty() && !chunkBatchFinishedFut.isDone()
                    && System.nanoTime() < chunkDeadline) {
                Thread.sleep(20);
            }
            if (receivedChunks.isEmpty() && !chunkBatchFinishedFut.isDone()) {
                throw new AssertionError("Timed out waiting for initial chunks (chunks=" + receivedChunks.size()
                    + ", batchFinished=" + chunkBatchFinishedFut.isDone() + ")");
            }
            if (movementParity) {
                var login = corrections.poll(10, TimeUnit.SECONDS);
                if (login == null) throw new AssertionError("No initial position");
                var spawn = login.change().position();
                conn.send(new net.minecraft.network.protocol.game.ServerboundPlayerLoadedPacket());
                // Keep the initial teleport acknowledgement out of the first movement budget.
                Thread.sleep(250);
                // Slow world initialization can send a second spawn sync before any input.
                while (!corrections.isEmpty()) {
                    var sync = corrections.remove().change().position();
                    if (sync.distanceToSqr(spawn) > 1.e-10) throw new AssertionError("Unexpected spawn sync " + sync);
                }
                conn.send(new ServerboundMovePlayerPacket.Pos(spawn.x + 10, spawn.y, spawn.z, true, false));
                conn.send(net.minecraft.network.protocol.game.ServerboundClientTickEndPacket.INSTANCE);
                for (int distance : new int[]{11, 127, 128, 129}) {
                    Thread.sleep(200);
                    conn.send(new ServerboundMovePlayerPacket.Pos(spawn.x + 10 + distance, spawn.y, spawn.z, true, false));
                    conn.send(net.minecraft.network.protocol.game.ServerboundClientTickEndPacket.INSTANCE);
                    var correction = corrections.poll(5, TimeUnit.SECONDS);
                    if (correction == null) throw new AssertionError("Missing correction for " + distance);
                    var pos = correction.change().position();
                    if (pos.distanceToSqr(spawn.add(10, 0, 0)) > 1.e-10) {
                        throw new AssertionError("Unexpected rollback for " + distance + ": " + spawn + " -> " + pos);
                    }
                    System.out.println("MOVEMENT dx=" + distance + " rollback=" + (pos.x - spawn.x));
                }
                // Send several complete client ticks back-to-back. The last
                // jump exceeds the budget even if a server tick splits the burst.
                Thread.sleep(200);
                for (double x : new double[]{19.5, 28.5, 37.5, 97.5}) {
                    sendPosition(conn, x, -48, 0.5);
                }
                var burst = corrections.poll(5, TimeUnit.SECONDS);
                if (burst == null || burst.change().position().distanceToSqr(37.5, -48, 0.5) > 1.e-10) {
                    throw new AssertionError("Unexpected burst rollback " + burst);
                }
                System.out.println("MOVEMENT dx=burst rollback=" + burst.change().position().x);
                Thread.sleep(200);
                for (double x : new double[]{28.5, 19.5, 10.5}) {
                    sendPosition(conn, x, -48, 0.5);
                }
                // Walk up a slab and down again. A one-millionth of a block
                // of edge noise is tolerated, a real overlap must be corrected.
                if (spawn.distanceToSqr(0.5, -48, 0.5) > 1.e-10) {
                    throw new AssertionError("Unexpected movement spawn " + spawn);
                }
                for (double[] target : new double[][]{{-47.5, 1.5}, {-48, 2.5}, {-48, 2.700001}, {-48, 2.71}}) {
                    Thread.sleep(150);
                    conn.send(new ServerboundMovePlayerPacket.Pos(10.5, target[0], target[1], true, false));
                    conn.send(net.minecraft.network.protocol.game.ServerboundClientTickEndPacket.INSTANCE);
                }
                var edge = corrections.poll(5, TimeUnit.SECONDS);
                if (edge == null || edge.change().position().distanceToSqr(10.5, -48, 2.700001) > 1.e-14) {
                    throw new AssertionError("Unexpected edge rollback " + edge);
                }
                System.out.println("MOVEMENT dx=edge rollback=" + edge.change().position().z);
                Thread.sleep(200);
                conn.send(new ServerboundMovePlayerPacket.Pos(14.5, -46, 2.5, true, false));
                conn.send(net.minecraft.network.protocol.game.ServerboundClientTickEndPacket.INSTANCE);
                Thread.sleep(200);
                conn.send(new ServerboundPlayerInputPacket(new net.minecraft.world.entity.player.Input(
                    false, false, false, false, false, true, false)));
                sendPosition(conn, 15.8, -46, 2.5);
                var ledge = corrections.poll(5, TimeUnit.SECONDS);
                if (ledge == null || ledge.change().position().distanceToSqr(14.5, -46, 2.5) > 1.e-10) {
                    throw new AssertionError("Unexpected sneak rollback " + ledge);
                }
                System.out.println("MOVEMENT dx=sneak rollback=" + ledge.change().position().x);
                conn.send(new ServerboundPlayerInputPacket(new net.minecraft.world.entity.player.Input(
                    false, false, false, false, false, false, false)));
                // Enter the channel from above, report one predicted current increment,
                // then force a rollback to read back the last accepted server position.
                Thread.sleep(200);
                sendPosition(conn, 14.5, -44, 2.5);
                Thread.sleep(200);
                sendPosition(conn, 11.5, -44, 6.5);
                Thread.sleep(200);
                horizontalImpulses.set(0);
                sendPosition(conn, 11.5, -46, 6.5);
                Thread.sleep(200);
                sendPosition(conn, 11.514, -46, 6.5);
                Thread.sleep(350);
                sendPosition(conn, 41.514, -46, 6.5);
                var current = corrections.poll(5, TimeUnit.SECONDS);
                if (current == null || current.change().position().distanceToSqr(11.514, -46, 6.5) > 1.e-10
                        || horizontalImpulses.get() != 0) {
                    throw new AssertionError("Unexpected current correction " + current + " impulses " + horizontalImpulses);
                }
                System.out.println("MOVEMENT dx=current rollback=" + current.change().position().x);
                Thread.sleep(200);
                sendPosition(conn, 11.514, -44, 6.5);
                if (paperMovement) awaitFixture("ELYTRA");
                Thread.sleep(200);
                sendPosition(conn, 10.5, -42, 2.700001);
                Thread.sleep(200);
                // The public packet constructor requires an Entity. Decode the same
                // fields through Mojang's codec for this headless connection.
                var command = new FriendlyByteBuf(io.netty.buffer.Unpooled.buffer());
                try {
                    command.writeVarInt(loginPkt.playerId());
                    command.writeEnum(net.minecraft.network.protocol.game.ServerboundPlayerCommandPacket.Action.START_FALL_FLYING);
                    command.writeVarInt(0);
                    conn.send(net.minecraft.network.protocol.game.ServerboundPlayerCommandPacket.STREAM_CODEC.decode(command));
                } finally {
                    command.release();
                }
                Thread.sleep(200);
                sendPosition(conn, 27.5, -42, 2.700001);
                Thread.sleep(200);
                sendPosition(conn, 45.5, -42, 2.700001);
                var glide = corrections.poll(5, TimeUnit.SECONDS);
                if (glide == null || glide.change().position().distanceToSqr(27.5, -42, 2.700001) > 1.e-10) {
                    throw new AssertionError("Unexpected glide rollback " + glide);
                }
                System.out.println("MOVEMENT dx=glide rollback=" + glide.change().position().x);
                // The attempted overlap is rejected. It must not be treated as a
                // second server-simulated crash based on packet distance.
                Thread.sleep(250);
                float healthBeforeWall = latestHealth.get();
                sendPosition(conn, 27.5, -42, 3.699999);
                Thread.sleep(200);
                sendPosition(conn, 27.5, -42, 4.5);
                var wall = corrections.poll(5, TimeUnit.SECONDS);
                Thread.sleep(200);
                if (wall == null || wall.change().position().distanceToSqr(27.5, -42, 3.699999) > 1.e-10
                        || latestHealth.get() < healthBeforeWall) {
                    throw new AssertionError("Unexpected gliding wall contact " + wall + " health " + latestHealth.get());
                }
                System.out.println("MOVEMENT dx=glide_wall rollback=" + wall.change().position().z);
                sendPosition(conn, 27.5, -42, 2.700001);
                if (paperMovement) {
                    awaitFixture("BOAT");
                    Thread.sleep(300);
                    vehicleCorrections.clear();
                    for (double x : new double[]{47.5, 68.5}) {
                        var target = net.minecraft.core.PositionAndRotation.of(new net.minecraft.world.phys.Vec3(x, -42, 2.5), 0, 0);
                        conn.send(new net.minecraft.network.protocol.game.ServerboundMoveVehiclePacket(target, false));
                        conn.send(net.minecraft.network.protocol.game.ServerboundClientTickEndPacket.INSTANCE);
                        Thread.sleep(200);
                        if (x == 47.5 && !vehicleCorrections.isEmpty()) {
                            throw new AssertionError("Accepted vehicle movement was echoed");
                        }
                    }
                    var boat = vehicleCorrections.poll(5, TimeUnit.SECONDS);
                    if (boat == null || Math.abs(boat.x - 47.5) > 1.e-6) {
                        throw new AssertionError("Unexpected boat rollback " + boat);
                    }
                    System.out.println("BOAT rollback=" + boat.x);
                    for (String mode : new String[]{"CREATIVE", "SPECTATOR"}) {
                        awaitFixture(mode);
                        Thread.sleep(300);
                        var initial = corrections.peek();
                        while (!corrections.isEmpty()) initial = corrections.remove();
                        if (initial == null || initial.change().position().distanceToSqr(0.5, -42, 0.5) > 1.e-10) {
                            throw new AssertionError("Missing mode teleport " + mode + " " + initial);
                        }
                        if (mode.equals("CREATIVE")) {
                            var abilities = new net.minecraft.world.entity.player.Abilities();
                            abilities.flying = true;
                            conn.send(new net.minecraft.network.protocol.game.ServerboundPlayerAbilitiesPacket(abilities));
                        }
                        // Creative crosses the wall to a clear box. Spectator lands inside it.
                        double accepted = mode.equals("CREATIVE") ? 10.5 : 5.5;
                        sendPosition(conn, accepted, -42, 0.5);
                        Thread.sleep(200);
                        sendPosition(conn, accepted + 11, -42, 0.5);
                        var rejected = corrections.poll(5, TimeUnit.SECONDS);
                        if (rejected == null || rejected.change().position().distanceToSqr(accepted, -42, 0.5) > 1.e-10) {
                            throw new AssertionError("Unexpected " + mode + " rollback " + rejected);
                        }
                        System.out.println("MODE " + mode + " rollback=" + accepted);
                    }
                    awaitFixture("UNCHECKED");
                    sendPosition(conn, 25.5, -42, 0.5);
                    Thread.sleep(200);
                    awaitFixture("CHECKED");
                    sendPosition(conn, 45.5, -42, 0.5);
                    var checked = corrections.poll(5, TimeUnit.SECONDS);
                    if (checked == null || checked.change().position().distanceToSqr(25.5, -42, 0.5) > 1.e-10) {
                        throw new AssertionError("Unexpected movement rule rollback " + checked);
                    }
                    awaitFixture("REMOTE");
                    remotePosition.get(10, TimeUnit.SECONDS);
                    if (!remoteChunk.get(15, TimeUnit.SECONDS)) {
                        throw new AssertionError("Destination chunk arrived before remote teleport");
                    }
                    System.out.println("REMOTE position before chunk 256,0");
                    awaitFixture("DEPART");
                }
                conn.disconnect(net.minecraft.network.chat.Component.literal("Movement complete"));
                return;
            }
            compareEndPortal(conn, loginPkt, playerPosFut.get(10, TimeUnit.SECONDS),
                blockUpdates, blockAcks, respawnFut, portalArrival);
            return;
        }
        ClientboundSetDefaultSpawnPositionPacket defaultSpawn = defaultSpawnFut.get(5, TimeUnit.SECONDS);
        ClientboundPlayerPositionPacket playerPos = playerPosFut.get(5, TimeUnit.SECONDS);
        ClientboundGameEventPacket gameEvent = gameEventFut.get(5, TimeUnit.SECONDS);
        ClientboundSetChunkCacheCenterPacket center = chunkCenterFut.get(5, TimeUnit.SECONDS);
        ClientboundChunkBatchFinishedPacket batchFin = chunkBatchFinishedFut.get(5, TimeUnit.SECONDS);
        ClientboundCommandsPacket commandsPkt = commandsFut.get(5, TimeUnit.SECONDS);
        ClientboundContainerSetContentPacket invPkt = inventoryFut.get(5, TimeUnit.SECONDS);
        ClientboundSetTimePacket timePkt = timeFut.get(5, TimeUnit.SECONDS);
        ClientboundPlayerInfoUpdatePacket infoPkt = playerInfoFut.get(5, TimeUnit.SECONDS);

        if (gameEvent.getEvent() != ClientboundGameEventPacket.LEVEL_CHUNKS_LOAD_START) {
            throw new AssertionError("Expected LEVEL_CHUNKS_LOAD_START, got " + gameEvent.getEvent());
        }
        if (receivedChunks.size() != batchFin.batchSize() || receivedChunks.isEmpty()) {
            throw new AssertionError("Chunk count mismatch: received=" + receivedChunks.size() + " batchSize=" + batchFin.batchSize());
        }
        if (invPkt.items().size() != 46) {
            throw new AssertionError("Expected 46 inventory slots, got " + invPkt.items().size());
        }

        if (scenario.equals("end_progression_rejoin")) {
            var spawn = loginPkt.commonPlayerSpawnInfo();
            if (!spawn.dimension().identifier().toString().equals("minecraft:the_end")
                    || spawn.gameType() != net.minecraft.world.level.GameType.SURVIVAL) {
                throw new AssertionError("Rejoin should restore the End dimension and Survival mode");
            }
            if (invPkt.items().stream().anyMatch(item -> item.is(net.minecraft.world.item.Items.ENDER_EYE))) {
                throw new AssertionError("Consumed eyes returned after restart");
            }
            var arrival = receivedChunks.stream().filter(c -> c.x() == 6 && c.z() == 0)
                .findFirst().orElseThrow(() -> new AssertionError("Missing End arrival chunk"));
            var factory = PalettedContainerFactory.create(frozenRegistriesRef.get());
            var buffer = arrival.chunkData().getReadBuffer();
            LevelChunkSection floor = null;
            for (int i = 0; i < 4; i++) {
                floor = new LevelChunkSection(factory);
                floor.read(buffer);
            }
            if (!floor.getBlockState(4, 0, 0).is(Blocks.OBSIDIAN)) {
                throw new AssertionError("End arrival platform was lost after restart");
            }
            conn.disconnect(net.minecraft.network.chat.Component.literal("End restart fixture complete"));
            return;
        }

        // Decode chunk (0, 0) using Mojang's own LevelChunkSection.read()!
        ClientboundLevelChunkWithLightPacket chunk0 = receivedChunks.stream()
            .filter(c -> c.x() == 0 && c.z() == 0)
            .findFirst()
            .orElseThrow(() -> new AssertionError("Missing chunk (0, 0)"));
        PalettedContainerFactory palFactory = PalettedContainerFactory.create(frozenRegistriesRef.get());
        FriendlyByteBuf chunkBuf = chunk0.chunkData().getReadBuffer();
        LevelChunkSection bottomSection = palFactory.createForBlockStates() != null ? new LevelChunkSection(palFactory) : null;
        bottomSection.read(chunkBuf);
        BlockState floorBlock = bottomSection.getBlockState(0, 0, 0);
        String actualFloorId = BuiltInRegistries.BLOCK.getKey(floorBlock.getBlock()).toString();
        if (!actualFloorId.equals(expectedFloor)) {
            throw new AssertionError("Expected floor block " + expectedFloor + ", got " + actualFloorId);
        }
        // Read remaining 23 sections to assert exact buffer consumption!
        for (int i = 1; i < 24; i++) {
            LevelChunkSection sec = new LevelChunkSection(palFactory);
            sec.read(chunkBuf);
        }
        if (chunkBuf.readableBytes() != 0) {
            throw new AssertionError("Trailing bytes in chunk buffer: " + chunkBuf.readableBytes());
        }
        System.out.println("[Play/Chunks] OK: decoded " + receivedChunks.size() + " chunks via vanilla LevelChunkSection (floor=" + floorBlock + ", 0 trailing bytes)");

        if (scenario.equals("end_progression")) {
            if (loginPkt.commonPlayerSpawnInfo().gameType() != net.minecraft.world.level.GameType.SURVIVAL) {
                throw new AssertionError("End portal progression fixture must start in Survival");
            }
            var pickup = net.minecraft.world.inventory.ContainerInput.PICKUP;
            var craftAll = net.minecraft.world.inventory.ContainerInput.QUICK_MOVE;
            var crafting = clickPlayerInventory(conn, contentUpdates, invPkt, 36, pickup);
            crafting = clickPlayerInventory(conn, contentUpdates, crafting, 1, pickup);
            crafting = clickPlayerInventory(conn, contentUpdates, crafting, 0, craftAll);
            if (!crafting.items().get(36).is(net.minecraft.world.item.Items.BLAZE_POWDER)) {
                throw new AssertionError("Blaze rods did not craft into powder");
            }
            crafting = clickPlayerInventory(conn, contentUpdates, crafting, 36, pickup);
            crafting = clickPlayerInventory(conn, contentUpdates, crafting, 1, pickup);
            crafting = clickPlayerInventory(conn, contentUpdates, crafting, 37, pickup);
            crafting = clickPlayerInventory(conn, contentUpdates, crafting, 2, pickup);
            crafting = clickPlayerInventory(conn, contentUpdates, crafting, 0, craftAll);
            if (!crafting.items().get(36).is(net.minecraft.world.item.Items.ENDER_EYE)
                    || crafting.items().get(36).getCount() != 12) {
                throw new AssertionError("Powder and pearls did not craft twelve eyes");
            }
            conn.send(new ServerboundMovePlayerPacket.Pos(3.5, -48.0, 3.5, true, false));
            conn.send(net.minecraft.network.protocol.game.ServerboundClientTickEndPacket.INSTANCE);
            var frames = new java.util.ArrayList<BlockPos>();
            for (int k = 2; k <= 4; k++) {
                frames.add(new BlockPos(k, -48, 1));
                frames.add(new BlockPos(k, -48, 5));
                frames.add(new BlockPos(1, -48, k));
                frames.add(new BlockPos(5, -48, k));
            }
            int sequence = 100;
            for (BlockPos frame : frames) {
                conn.send(new ServerboundUseItemOnPacket(net.minecraft.world.InteractionHand.MAIN_HAND,
                    new net.minecraft.world.phys.BlockHitResult(
                        new net.minecraft.world.phys.Vec3(frame.getX() + 0.5, frame.getY() + 0.8125, frame.getZ() + 0.5),
                        Direction.UP, frame, false), sequence));
                var update = awaitBlockUpdate(blockUpdates, frame, 5000);
                if (!update.getBlockState().getValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.EYE)) {
                    throw new AssertionError("Unfilled frame at " + frame);
                }
                awaitAck(blockAcks, sequence++, 5000);
            }
            var endPortal = awaitBlockUpdate(blockUpdates, new BlockPos(4, -48, 4), 5000);
            if (!endPortal.getBlockState().is(Blocks.END_PORTAL)) {
                throw new AssertionError("Expected a live portal after placing the twelfth eye");
            }
            conn.send(new ServerboundMovePlayerPacket.Pos(3.55, -48.0, 3.5, true, false));
            var respawn = respawnFut.get(15, TimeUnit.SECONDS);
            if (!respawn.commonPlayerSpawnInfo().dimension().identifier().toString().equals("minecraft:the_end")) {
                throw new AssertionError("The activated portal did not transport the player to the End");
            }
            if (bossEvents.poll(15, TimeUnit.SECONDS) == null) {
                throw new AssertionError("No dragon boss bar after entering the End through the portal");
            }
            conn.disconnect(net.minecraft.network.chat.Component.literal("Survival end portal fixture complete"));
            return;
        }

        // Test gameplay roundtrips: Move + Break block + Chat command (/list)
        conn.send(new ServerboundMovePlayerPacket.Pos(2.5, -48.0, 2.5, true, false));
        conn.send(new ServerboundPlayerActionPacket(
            ServerboundPlayerActionPacket.Action.START_DESTROY_BLOCK,
            new BlockPos(0, -49, 0),
            Direction.UP,
            7
        ));
        ClientboundBlockUpdatePacket blkUpd = awaitBlockUpdate(blockUpdates, new BlockPos(0, -49, 0), 5000);
        ClientboundBlockChangedAckPacket blkAck = awaitAck(blockAcks, 7, 5000);
        if (!blkUpd.getBlockState().isAir() || blkAck.sequence() != 7) {
            throw new AssertionError("Block break mismatch: state=" + blkUpd.getBlockState() + " seq=" + blkAck.sequence());
        }
        System.out.println("[Play/BlockBreak] OK: blockUpdate=" + blkUpd.getBlockState() + ", ackSeq=" + blkAck.sequence());

        conn.send(new ServerboundChatCommandPacket("tps"));
        String replyText = awaitChat(chats, "TPS", 5000);
        if (!replyText.contains("TPS")) {
            throw new AssertionError("Expected /tps reply to contain TPS, got: " + replyText);
        }
        System.out.println("[Play/Command] OK: /tps -> " + replyText);

        if (scenario.equals("antixray")) {
            runAntiXrayScenario(conn, palFactory, receivedChunks, activeBatchFinishedRef, blockUpdates, blockAcks, chats);
            return;
        }
        if (scenario.equals("phase5")) {
            ClientboundPlayerAbilitiesPacket ab = abilitiesFut.get(5, TimeUnit.SECONDS);
            if (!ab.canFly()) {
                throw new AssertionError("Creative player must receive canFly=true in PlayerAbilitiesPacket");
            }
            runPhase5Scenario(
                conn,
                frozenRegistriesRef.get(),
                entityDatas,
                openScreens,
                signEditors,
                blockEntityDatas,
                containerCloses,
                receivedChunks,
                activeBatchFinishedRef,
                chats,
                disconnectErr
            );
            conn.disconnect(net.minecraft.network.chat.Component.literal("Phase 5 test complete"));
            return;
        }
        if (scenario.equals("a4")) {
            for (String kind : List.of("sheep", "creeper")) {
                boolean sheep = kind.equals("sheep");
                addEntities.clear();
                entityDatas.clear();
                explodes.clear();
                var tool = sheep ? net.minecraft.world.item.Items.SHEARS : net.minecraft.world.item.Items.FLINT_AND_STEEL;
                conn.send(new ServerboundSetCreativeModeSlotPacket(36, new net.minecraft.world.item.ItemStack(tool)));
                conn.send(new ServerboundChatCommandPacket("summon " + kind));
                awaitChat(chats, "Summoned minecraft:" + kind, 5000);
                int mob = -1;
                long until = System.currentTimeMillis() + 5000;
                while (System.currentTimeMillis() < until) {
                    var spawn = addEntities.poll(200, TimeUnit.MILLISECONDS);
                    if (spawn != null && BuiltInRegistries.ENTITY_TYPE.getKey(spawn.getType()).toString().equals("minecraft:" + kind)) {
                        mob = spawn.getId();
                        break;
                    }
                }
                if (mob < 0) throw new AssertionError("Missing spawn for " + kind);
                conn.send(new net.minecraft.network.protocol.game.ServerboundInteractPacket(
                    mob, net.minecraft.world.InteractionHand.MAIN_HAND, net.minecraft.world.phys.Vec3.ZERO, false));
                boolean updated = false;
                until = System.currentTimeMillis() + 5000;
                while (!updated && System.currentTimeMillis() < until) {
                    var data = entityDatas.poll(200, TimeUnit.MILLISECONDS);
                    if (data == null || data.id() != mob) continue;
                    for (var entry : data.packedItems()) {
                        if (entry.id() != 18) continue;
                        updated = sheep ? entry.value() instanceof Byte wool && (wool & 16) != 0
                                        : Boolean.TRUE.equals(entry.value());
                    }
                }
                if (!updated) throw new AssertionError("Missing interaction metadata for " + kind);
                if (!sheep && explodes.poll(5, TimeUnit.SECONDS) == null) {
                    throw new AssertionError("Ignition did not result in a creeper explosion");
                }
            }
            conn.disconnect(net.minecraft.network.chat.Component.literal("A4 test complete"));
            return;
        }
        if (scenario.equals("phase6")) {
            runPhase6Scenario(
                conn,
                palFactory,
                chunk0,
                entityDatas,
                addEntities,
                bossEvents,
                explodes,
                particles,
                lightUpdates,
                receivedChunks,
                activeBatchFinishedRef,
                respawnFut,
                chats,
                disconnectErr
            );
            conn.disconnect(net.minecraft.network.chat.Component.literal("Phase 6 test complete"));
            return;
        }

        if (scenario.equals("phase7")) {
            long deadline = System.currentTimeMillis() + 10_000L;
            boolean sawBundle = false;
            boolean sawMovePos = false;
            boolean sawMovePosRot = false;
            boolean sawMoveRot = false;
            boolean sawPosSync = false;
            boolean sawRemove = false;
            while (System.currentTimeMillis() < deadline
                && !(sawBundle && sawMovePos && sawMovePosRot && sawMoveRot && sawPosSync && sawRemove)) {
                if (disconnectErr.isDone()) {
                    throw new AssertionError("Packet decode error during phase7", disconnectErr.get());
                }
                if (bundles.poll() != null) sawBundle = true;
                ClientboundMoveEntityPacket mv = moveEntities.poll();
                if (mv instanceof ClientboundMoveEntityPacket.Pos) sawMovePos = true;
                if (mv instanceof ClientboundMoveEntityPacket.PosRot) sawMovePosRot = true;
                if (mv instanceof ClientboundMoveEntityPacket.Rot) sawMoveRot = true;
                if (posSyncs.poll() != null) sawPosSync = true;
                if (removeEntities.poll() != null) sawRemove = true;
                Thread.sleep(20);
            }
            if (!(sawBundle && sawMovePos && sawMovePosRot && sawMoveRot && sawPosSync && sawRemove)) {
                throw new AssertionError(
                    "Phase 7 interop missing packets: bundle=" + sawBundle
                        + " movePos=" + sawMovePos
                        + " movePosRot=" + sawMovePosRot
                        + " moveRot=" + sawMoveRot
                        + " posSync=" + sawPosSync
                        + " remove=" + sawRemove
                );
            }
            if (disconnectErr.isDone()) {
                throw new AssertionError("Unexpected disconnect in phase7", disconnectErr.get());
            }
            System.out.println("[Phase7/Interop] OK: vanilla 26.3 decoded Bundle, MoveEntity.Pos, MoveEntity.PosRot, MoveEntity.Rot, EntityPositionSync, RemoveEntities with 0 errors");
            conn.disconnect(net.minecraft.network.chat.Component.literal("Phase 7 test complete"));
            return;
        }

        if (scenario.equals("protocol_parity")) {
            // 1. Verify initial PlayerInfoUpdate contains ADD_PLAYER | UPDATE_GAME_MODE | UPDATE_LISTED
            ClientboundPlayerInfoUpdatePacket initialInfo = playerInfoFut.get(5, TimeUnit.SECONDS);
            if (!initialInfo.actions().contains(ClientboundPlayerInfoUpdatePacket.Action.ADD_PLAYER)
                || !initialInfo.actions().contains(ClientboundPlayerInfoUpdatePacket.Action.UPDATE_GAME_MODE)
                || !initialInfo.actions().contains(ClientboundPlayerInfoUpdatePacket.Action.UPDATE_LISTED)) {
                throw new AssertionError("Initial PlayerInfoUpdate missing expected actions: " + initialInfo.actions());
            }

            // 2. Send ServerboundMovePlayerPacket.Rot (32) and StatusOnly (33)
            conn.send(new ServerboundMovePlayerPacket.Rot(135.0f, -20.0f, true, false));
            conn.send(new ServerboundMovePlayerPacket.StatusOnly(true, false));

            // 3. Send Play-phase ServerboundClientInformationPacket (14) with 9 fields
            conn.send(new ServerboundClientInformationPacket(
                new net.minecraft.server.level.ClientInformation(
                    "en_us",
                    2,
                    net.minecraft.world.entity.player.ChatVisiblity.FULL,
                    true,
                    0x7F,
                    net.minecraft.world.entity.HumanoidArm.LEFT,
                    false,
                    true,
                    net.minecraft.server.level.ParticleStatus.ALL
                )
            ));

            // 4. Send extended ItemComponents on Leather Chestplate into armor slot 6 -> triggers ContainerSetSlot + UpdateAttributes (134)
            net.minecraft.world.item.ItemStack chest = new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.LEATHER_CHESTPLATE);
            chest.set(
                net.minecraft.core.component.DataComponents.LORE,
                new net.minecraft.world.item.component.ItemLore(List.of(net.minecraft.network.chat.Component.literal("ZCraft Parity")))
            );
            chest.set(
                net.minecraft.core.component.DataComponents.DYED_COLOR,
                new net.minecraft.world.item.component.DyedItemColor(0x3366CC)
            );
            chest.set(net.minecraft.core.component.DataComponents.REPAIR_COST, 3);
            net.minecraft.nbt.CompoundTag customTag = new net.minecraft.nbt.CompoundTag();
            customTag.putInt("zcraft_proto", 777);
            chest.set(
                net.minecraft.core.component.DataComponents.CUSTOM_DATA,
                net.minecraft.world.item.component.CustomData.of(customTag)
            );
            slotUpdates.clear();
            attrUpdates.clear();
            conn.send(new ServerboundSetCreativeModeSlotPacket(6, chest));

            ClientboundContainerSetSlotPacket slotEcho = slotUpdates.poll(5, TimeUnit.SECONDS);
            if (slotEcho == null || slotEcho.getSlot() != 6) {
                throw new AssertionError("Did not receive echoed slot 6 update");
            }
            var dyed = slotEcho.getItem().get(net.minecraft.core.component.DataComponents.DYED_COLOR);
            if (dyed == null || dyed.rgb() != 0x3366CC) {
                throw new AssertionError("DyedItemColor did not round-trip: " + dyed);
            }
            var lore = slotEcho.getItem().get(net.minecraft.core.component.DataComponents.LORE);
            if (lore == null || lore.lines().isEmpty()) {
                throw new AssertionError("ItemLore did not round-trip");
            }

            ClientboundUpdateAttributesPacket attrPkt = attrUpdates.poll(5, TimeUnit.SECONDS);
            if (attrPkt == null || attrPkt.getValues().isEmpty()) {
                throw new AssertionError("Did not receive ClientboundUpdateAttributesPacket (134) after equipping armor");
            }

            // 5. Send ServerboundContainerClickPacket (18) with HashedStack
            contentUpdates.clear();
            it.unimi.dsi.fastutil.ints.Int2ObjectOpenHashMap<net.minecraft.network.HashedStack> changed =
                new it.unimi.dsi.fastutil.ints.Int2ObjectOpenHashMap<>();
            changed.put(36, net.minecraft.network.HashedStack.EMPTY);
            conn.send(new ServerboundContainerClickPacket(
                0,
                999, // intentionally desynced state_id to verify server resync
                (short) 36,
                (byte) 0,
                net.minecraft.world.inventory.ContainerInput.PICKUP,
                changed,
                net.minecraft.network.HashedStack.EMPTY
            ));
            ClientboundContainerSetContentPacket resync = contentUpdates.poll(5, TimeUnit.SECONDS);
            if (resync == null) {
                throw new AssertionError("Did not receive ContainerSetContent resync after ContainerClick");
            }

            // 6. Switch gamemode -> verify PlayerInfoUpdate (UPDATE_GAME_MODE)
            playerInfos.clear();
            conn.send(new ServerboundChatCommandPacket("gamemode spectator"));
            boolean sawGmUpdate = false;
            long gmDeadline = System.currentTimeMillis() + 5000L;
            while (System.currentTimeMillis() < gmDeadline) {
                ClientboundPlayerInfoUpdatePacket p = playerInfos.poll(200, TimeUnit.MILLISECONDS);
                if (p != null && p.actions().contains(ClientboundPlayerInfoUpdatePacket.Action.UPDATE_GAME_MODE)) {
                    sawGmUpdate = true;
                    break;
                }
            }
            if (!sawGmUpdate) {
                throw new AssertionError("Did not receive UPDATE_GAME_MODE PlayerInfoUpdate after /gamemode spectator");
            }

            // 7. Cross-dimension transfer -> verify Respawn CommonPlayerSpawnInfo matches Login seed & non-flat Overworld
            receivedChunks.clear();
            CompletableFuture<ClientboundChunkBatchFinishedPacket> netherBatch = new CompletableFuture<>();
            activeBatchFinishedRef.set(netherBatch);
            conn.send(new ServerboundChatCommandPacket("tp minecraft:the_nether 0 64 0"));
            ClientboundRespawnPacket respawn = respawnFut.get(5, TimeUnit.SECONDS);
            if (respawn.commonPlayerSpawnInfo().seed() != loginPkt.commonPlayerSpawnInfo().seed()) {
                throw new AssertionError("Respawn hashed seed mismatch vs Login");
            }
            if (respawn.commonPlayerSpawnInfo().isFlat()) {
                throw new AssertionError("Expected non-flat Nether respawn in Noise world");
            }

            if (disconnectErr.isDone()) {
                throw new AssertionError("Packet decode error during protocol_parity", disconnectErr.get());
            }
            System.out.println("[ProtocolParity] OK: all MC 26.3 parity packets decoded with 0 errors");
            conn.disconnect(net.minecraft.network.chat.Component.literal("Protocol parity test complete"));
            return;
        }

        if (scenario.equals("phase8_gameplay")) {
            // 1. Place and open Anvil -> send ServerboundRenameItemPacket (49) -> expect OpenScreen + ContainerSetData
            openScreens.clear();
            conn.send(new ServerboundSetCreativeModeSlotPacket(
                36, new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.ANVIL)
            ));
            BlockPos anvilPos = new BlockPos(2, -48, 4);
            conn.send(new ServerboundUseItemOnPacket(
                net.minecraft.world.InteractionHand.MAIN_HAND,
                new net.minecraft.world.phys.BlockHitResult(
                    new net.minecraft.world.phys.Vec3(2.5, -48.0, 4.5), Direction.UP, new BlockPos(2, -49, 4), false),
                101
            ));
            Thread.sleep(200);
            conn.send(new ServerboundUseItemOnPacket(
                net.minecraft.world.InteractionHand.MAIN_HAND,
                new net.minecraft.world.phys.BlockHitResult(
                    new net.minecraft.world.phys.Vec3(2.5, -47.5, 4.5), Direction.UP, anvilPos, false),
                102
            ));
            ClientboundOpenScreenPacket anvilScreen = openScreens.poll(5, TimeUnit.SECONDS);
            if (anvilScreen == null) {
                throw new AssertionError("Did not receive OpenScreen for Anvil");
            }
            conn.send(new net.minecraft.network.protocol.game.ServerboundRenameItemPacket("ZCraftBlade"));
            Thread.sleep(150);
            conn.send(new ServerboundContainerClosePacket(anvilScreen.getContainerId()));

            // 2. Place and open Brewing Stand
            openScreens.clear();
            conn.send(new ServerboundSetCreativeModeSlotPacket(
                36, new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.BREWING_STAND)
            ));
            BlockPos brewPos = new BlockPos(3, -48, 4);
            conn.send(new ServerboundUseItemOnPacket(
                net.minecraft.world.InteractionHand.MAIN_HAND,
                new net.minecraft.world.phys.BlockHitResult(
                    new net.minecraft.world.phys.Vec3(3.5, -48.0, 4.5), Direction.UP, new BlockPos(3, -49, 4), false),
                103
            ));
            Thread.sleep(200);
            conn.send(new ServerboundUseItemOnPacket(
                net.minecraft.world.InteractionHand.MAIN_HAND,
                new net.minecraft.world.phys.BlockHitResult(
                    new net.minecraft.world.phys.Vec3(3.5, -47.5, 4.5), Direction.UP, brewPos, false),
                104
            ));
            ClientboundOpenScreenPacket brewScreen = openScreens.poll(5, TimeUnit.SECONDS);
            if (brewScreen == null) {
                throw new AssertionError("Did not receive OpenScreen for Brewing Stand");
            }
            conn.send(new ServerboundContainerClosePacket(brewScreen.getContainerId()));

            // 3. Place and open Ender Chest
            openScreens.clear();
            conn.send(new ServerboundSetCreativeModeSlotPacket(
                36, new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.ENDER_CHEST)
            ));
            BlockPos echestPos = new BlockPos(4, -48, 4);
            conn.send(new ServerboundUseItemOnPacket(
                net.minecraft.world.InteractionHand.MAIN_HAND,
                new net.minecraft.world.phys.BlockHitResult(
                    new net.minecraft.world.phys.Vec3(4.5, -48.0, 4.5), Direction.UP, new BlockPos(4, -49, 4), false),
                105
            ));
            Thread.sleep(200);
            conn.send(new ServerboundUseItemOnPacket(
                net.minecraft.world.InteractionHand.MAIN_HAND,
                new net.minecraft.world.phys.BlockHitResult(
                    new net.minecraft.world.phys.Vec3(4.5, -47.5, 4.5), Direction.UP, echestPos, false),
                106
            ));
            ClientboundOpenScreenPacket echestScreen = openScreens.poll(5, TimeUnit.SECONDS);
            if (echestScreen == null) {
                throw new AssertionError("Did not receive OpenScreen for Ender Chest");
            }
            conn.send(new ServerboundContainerClosePacket(echestScreen.getContainerId()));

            // 4. Exercise Phase 8 SB packets (PaddleBoat, SelectTrade, SetBeacon)
            conn.send(new net.minecraft.network.protocol.game.ServerboundPaddleBoatPacket(true, false));
            conn.send(new net.minecraft.network.protocol.game.ServerboundSelectTradePacket(0));
            conn.send(new net.minecraft.network.protocol.game.ServerboundSetBeaconPacket(
                java.util.Optional.empty(), java.util.Optional.empty()));
            Thread.sleep(200);

            if (disconnectErr.isDone()) {
                throw new AssertionError("Packet decode error during phase8_gameplay", disconnectErr.get());
            }
            System.out.println("[Phase8Gameplay] OK: workstations and Phase 8 packets decoded with 0 errors");
            conn.disconnect(net.minecraft.network.chat.Component.literal("Phase 8 gameplay test complete"));
            return;
        }

        // Cross-dimension transfer test: Overworld -> Nether via `/tp minecraft:the_nether 0 64 0`
        receivedChunks.clear();
        CompletableFuture<ClientboundChunkBatchFinishedPacket> netherBatchFut = new CompletableFuture<>();
        activeBatchFinishedRef.set(netherBatchFut);
        conn.send(new ServerboundChatCommandPacket("tp minecraft:the_nether 0 64 0"));

        ClientboundRespawnPacket respawnPkt = respawnFut.get(5, TimeUnit.SECONDS);
        String respawnDim = respawnPkt.commonPlayerSpawnInfo().dimension().identifier().toString();
        var respawnDimType = respawnPkt.commonPlayerSpawnInfo().dimensionType().value();
        if (!respawnDim.equals("minecraft:the_nether")) {
            throw new AssertionError("Expected respawn dimension minecraft:the_nether, got " + respawnDim);
        }
        if (respawnDimType.minY() != 0 || respawnDimType.height() != 256) {
            throw new AssertionError("Unexpected Nether dimension type bounds: minY=" + respawnDimType.minY() + " height=" + respawnDimType.height());
        }

        ClientboundChunkBatchFinishedPacket netherBatchFin = netherBatchFut.get(5, TimeUnit.SECONDS);
        if (receivedChunks.size() != netherBatchFin.batchSize() || receivedChunks.isEmpty()) {
            throw new AssertionError("Nether chunk count mismatch: received=" + receivedChunks.size() + " batchSize=" + netherBatchFin.batchSize());
        }
        ClientboundLevelChunkWithLightPacket netherChunk0 = receivedChunks.stream()
            .filter(c -> c.x() == 0 && c.z() == 0)
            .findFirst()
            .orElseThrow(() -> new AssertionError("Missing Nether chunk (0, 0)"));
        FriendlyByteBuf netherBuf = netherChunk0.chunkData().getReadBuffer();
        LevelChunkSection netherSec0 = new LevelChunkSection(palFactory);
        netherSec0.read(netherBuf);
        String netherFloorId = BuiltInRegistries.BLOCK.getKey(netherSec0.getBlockState(0, 0, 0).getBlock()).toString();
        if (!netherFloorId.equals("minecraft:bedrock")) {
            throw new AssertionError("Expected Nether floor minecraft:bedrock, got " + netherFloorId);
        }
        String netherRoofId = "";
        for (int i = 1; i < 16; i++) {
            LevelChunkSection sec = new LevelChunkSection(palFactory);
            sec.read(netherBuf);
            if (i == 7) {
                netherRoofId = BuiltInRegistries.BLOCK.getKey(sec.getBlockState(0, 15, 0).getBlock()).toString();
            }
        }
        if (!netherRoofId.equals("minecraft:bedrock")) {
            throw new AssertionError("Expected Nether ceiling (Y=127) minecraft:bedrock, got " + netherRoofId);
        }
        if (netherBuf.readableBytes() != 0) {
            throw new AssertionError("Trailing bytes in Nether chunk buffer: " + netherBuf.readableBytes());
        }
        System.out.println("[Play/DimensionTransfer] OK: Respawned into " + respawnDim
            + " (minY=0, height=256, decoded " + receivedChunks.size() + " x 16-section chunks, floor=" + netherFloorId + ", roof=" + netherRoofId + ")");

        if (disconnectErr.isDone()) {
            throw new AssertionError("Unexpected disconnect", disconnectErr.get());
        }
        System.out.println("[Summary] loginEntityId=" + loginPkt.playerId()
            + " spawn=" + defaultSpawn.respawnData().globalPos().pos()
            + " center=(" + center.getX() + "," + center.getZ() + ")"
            + " invSlots=" + invPkt.items().size()
            + " totalPlayPackets=" + totalPlayPackets.get());
        conn.disconnect(net.minecraft.network.chat.Component.literal("Test complete"));
    }

    private static void awaitFixture(String stage) throws Exception {
        System.out.println("FIXTURE " + stage);
        if (System.in.read() != '1') throw new AssertionError("Fixture setup failed: " + stage);
    }

    private static void sendPosition(Connection conn, double x, double y, double z) {
        conn.send(new ServerboundMovePlayerPacket.Pos(x, y, z, false, false));
        conn.send(net.minecraft.network.protocol.game.ServerboundClientTickEndPacket.INSTANCE);
    }

    private static io.netty.channel.EventLoop connectionEventLoop(Connection conn) {
        try {
            java.lang.reflect.Field field = Connection.class.getDeclaredField("channel");
            field.setAccessible(true);
            return ((io.netty.channel.Channel) field.get(conn)).eventLoop();
        } catch (ReflectiveOperationException e) {
            throw new RuntimeException(e);
        }
    }

    @SuppressWarnings({"unchecked", "rawtypes"})
    private static void applyServerTags(
        net.minecraft.core.WritableRegistry registry,
        net.minecraft.tags.TagNetworkSerialization.NetworkPayload payload
    ) {
        // Server-synced tags use server registry ids; for static registries both sides share the same vanilla ids.
        Map<net.minecraft.tags.TagKey<?>, List<net.minecraft.core.Holder<?>>> tags =
            net.minecraft.tags.TagLoader.loadTagsFromNetwork(payload, registry);
        registry.prepareTagReload(new net.minecraft.tags.TagLoader.LoadResult(registry.key(), tags)).apply();
    }

    @SuppressWarnings("unchecked")
    private static <T> HolderLookup.RegistryLookup<T> wrapWithLenientTags(Registry<T> reg) {
        return new HolderLookup.RegistryLookup.Delegate<T>() {
            @Override
            public HolderLookup.RegistryLookup<T> parent() {
                return reg;
            }

            @Override
            public java.util.Optional<net.minecraft.core.HolderSet.Named<T>> get(net.minecraft.tags.TagKey<T> id) {
                return reg.get(id).or(() -> java.util.Optional.of(
                    net.minecraft.core.HolderSet.emptyNamed(this, id)
                ));
            }
        };
    }
}
