//! Protocol 777 (Java 26.3) packet ID mappings. Each direction has its own ID namespace.
//! Macros generate static matches, not heap-allocated trait objects.
use super::{
    Decode, Encode, Reader, State, invalid,
    packets::{
        configuration::*,
        handshake::Handshake,
        login::{
            EncryptionRequest, EncryptionResponse, LoginAcknowledged, LoginDisconnect, LoginStart,
            LoginSuccess, SetCompression,
        },
        play::*,
        play_blocks::*,
        play_chat::*,
        play_common::*,
        play_entities::*,
        status::{Ping, Pong, StatusRequest, StatusResponse},
    },
    put_varint,
};
use std::io;

const fn assert_unique(entries: &[(State, i32)]) {
    let mut i = 0;
    while i < entries.len() {
        assert!(entries[i].1 >= 0, "packet ID must be non-negative");
        let mut j = i + 1;
        while j < entries.len() {
            assert!(
                entries[i].0 as u8 != entries[j].0 as u8 || entries[i].1 != entries[j].1,
                "duplicate packet ID in the same state and direction"
            );
            j += 1;
        }
        i += 1;
    }
}

macro_rules! serverbound_packets {
    ($( $state:ident { $( $id:literal => $variant:ident($packet:ty) ),* $(,)? } )*) => {
        const _: () = assert_unique(&[$($( (State::$state, $id), )*)*]);

        #[derive(Debug, PartialEq)]
        pub enum Serverbound {
            $($( $variant($packet), )*)*
        }

        $($(
            impl From<$packet> for Serverbound {
                fn from(packet: $packet) -> Self { Self::$variant(packet) }
            }
        )*)*

        pub fn decode(state: State, body: &[u8]) -> io::Result<Serverbound> {
            let mut reader = Reader::new(body);
            let id = reader.varint()?;
            let packet = match (state, id) {
                $($( (State::$state, $id) => Serverbound::$variant(
                    <$packet as Decode>::decode(&mut reader)?
                ), )*)*
                _ => return Err(invalid("unknown packet ID for connection state")),
            };
            // Always validate before running any business logic.
            reader.finish()?;
            Ok(packet)
        }

        impl Serverbound {
            pub fn state(&self) -> State {
                match self {
                    $($( Self::$variant(_) => State::$state, )*)*
                }
            }
        }
    };
}

macro_rules! clientbound_packets {
    ($( $state:ident { $( $id:literal => $variant:ident($packet:ty) ),* $(,)? } )*) => {
        const _: () = assert_unique(&[$($( (State::$state, $id), )*)*]);

        #[derive(Debug, PartialEq, Eq)]
        pub enum Clientbound {
            $($( $variant($packet), )*)*
        }

        $($(
            impl From<$packet> for Clientbound {
                fn from(packet: $packet) -> Self { Self::$variant(packet) }
            }
        )*)*

        impl Clientbound {
            pub fn state(&self) -> State {
                match self {
                    $($( Self::$variant(_) => State::$state, )*)*
                }
            }

            pub fn encode(&self) -> io::Result<Vec<u8>> {
                let mut out = Vec::new();
                match self {
                    $($( Self::$variant(packet) => {
                        put_varint($id, &mut out);
                        <$packet as Encode>::encode(packet, &mut out)?;
                    }, )*)*
                }
                Ok(out)
            }
        }
    };
}

// Pure protocol-777 serverbound packet definitions; handler routing lives in `crate::handler`.
serverbound_packets! {
    Handshake {
        0x00 => Handshake(Handshake),
    }
    Status {
        0x00 => StatusRequest(StatusRequest),
        0x01 => Ping(Ping),
    }
    Login {
        0x00 => LoginStart(LoginStart),
        0x01 => EncryptionResponse(EncryptionResponse),
        0x03 => LoginAcknowledged(LoginAcknowledged),
    }
    Configuration {
        0x00 => ConfigurationClientInformation(ConfigurationClientInformation),
        0x02 => ConfigurationPluginMessage(ConfigurationPluginMessage),
        0x03 => FinishConfigurationAcknowledged(FinishConfigurationAcknowledged),
        0x04 => ConfigurationKeepAliveResponse(ConfigurationKeepAliveResponse),
        0x06 => ResourcePackResponse(ResourcePackResponse),
        0x07 => KnownPacksResponse(KnownPacksResponse),
    }
    Play {
        0x00 => TeleportConfirm(TeleportConfirm),
        0x01 => Attack(Attack),
        0x05 => IgnoredChangeGameMode(IgnoredChangeGameMode),
        0x06 => ChatAcknowledgement(ChatAcknowledgement),
        0x07 => ChatCommand(ChatCommand),
        0x08 => SignedChatCommand(SignedChatCommand),
        0x09 => ChatMessage(ChatMessage),
        0x0a => ChatSessionUpdate(ChatSessionUpdate),
        0x0b => ChunkBatchReceived(ChunkBatchReceived),
        0x0c => ClientCommand(ClientCommand),
        0x0d => IgnoredClientTickEnd(IgnoredClientTickEnd),
        0x0e => PlayClientInformation(PlayClientInformation),
        0x0f => CommandCompletionRequest(CommandCompletionRequest),
        0x10 => ConfigurationAcknowledged(ConfigurationAcknowledged),
        0x12 => InventoryClickPacket(InventoryClickPacket),
        0x13 => CloseWindow(CloseWindow),
        0x16 => PlayPluginMessage(PlayPluginMessage),
        0x17 => IgnoredDebugSubscriptionRequest(IgnoredDebugSubscriptionRequest),
        0x1a => Interact(Interact),
        0x1c => KeepAliveResponse(KeepAliveResponse),
        0x1e => Position(Position),
        0x1f => PositionLook(PositionLook),
        0x20 => Look(Look),
        0x21 => Flying(Flying),
        0x24 => IgnoredPickItemFromBlock(IgnoredPickItemFromBlock),
        0x25 => IgnoredPickItemFromEntity(IgnoredPickItemFromEntity),
        0x26 => IgnoredPlayPingRequest(IgnoredPlayPingRequest),
        0x28 => Abilities(Abilities),
        0x29 => PlayerDigging(PlayerDigging),
        0x2a => EntityAction(EntityAction),
        0x2b => PlayerInput(PlayerInput),
        0x2c => IgnoredPlayerLoaded(IgnoredPlayerLoaded),
        0x2e => Punch(Punch),
        0x2f => IgnoredRecipeBookSettings(IgnoredRecipeBookSettings),
        0x30 => IgnoredRecipeBookSeen(IgnoredRecipeBookSeen),
        0x33 => IgnoredAdvancementTab(IgnoredAdvancementTab),
        0x36 => HeldItemSlot(HeldItemSlot),
        0x39 => CreativeSlot(CreativeSlot),
        0x3f => IgnoredSpectatorAction(IgnoredSpectatorAction),
        0x40 => IgnoredSpectate(IgnoredSpectate),
        0x42 => BlockPlace(BlockPlace),
        0x43 => UseItem(UseItem),
    }
}

clientbound_packets! {
    Status {
        0x00 => Status(StatusResponse),
        0x01 => Pong(Pong),
    }
    Login {
        0x00 => LoginDisconnect(LoginDisconnect),
        0x01 => EncryptionRequest(EncryptionRequest),
        0x02 => LoginSuccess(LoginSuccess),
        0x03 => SetCompression(SetCompression),
    }
    Configuration {
        0x02 => ConfigurationDisconnect(ConfigurationDisconnect),
        0x03 => FinishConfiguration(FinishConfiguration),
        0x04 => ConfigurationKeepAlive(ConfigurationKeepAlive),
        0x07 => RegistryData(RegistryData),
        0x09 => AddResourcePack(AddResourcePack),
        0x0d => FeatureFlags(FeatureFlags),
        0x0e => UpdateTags(UpdateTags),
        0x0f => SelectKnownPacks(SelectKnownPacks),
    }
    Play {
        0x00 => BundleDelimiter(BundleDelimiter),
        0x01 => SpawnEntity(SpawnEntity),
        0x02 => EntityAnimation(EntityAnimation),
        0x04 => BlockAck(BlockAck),
        0x05 => BlockDestruction(BlockDestruction),
        0x07 => BlockAction(BlockAction),
        0x08 => BlockUpdate(BlockUpdate),
        0x0a => ChangeDifficulty(ChangeDifficulty),
        0x0b => ChunkBatchFinished(ChunkBatchFinished),
        0x0c => ChunkBatchStart(ChunkBatchStart),
        0x0f => CommandCompletionResponse(CommandCompletionResponse),
        0x10 => DeclareCommands(DeclareCommands),
        0x11 => CloseContainer(CloseContainer),
        0x12 => InventoryContent(InventoryContent),
        0x13 => ContainerSetData(ContainerSetData),
        0x14 => SetInventorySlot(SetInventorySlot),
        0x19 => DamageEvent(DamageEvent),
        0x20 => PlayDisconnect(PlayDisconnect),
        0x26 => ForgetChunk(ForgetChunk),
        0x27 => GameEvent(GameEvent),
        0x2b => HurtAnimation(HurtAnimation),
        0x2c => WorldBorder(WorldBorder),
        0x2d => KeepAlive(KeepAlive),
        0x2e => ChunkData(ChunkData),
        0x2f => LevelEvent(LevelEvent),
        0x31 => LightUpdate(LightUpdate),
        0x32 => JoinGame(JoinGame),
        0x39 => EntityLook(EntityLook),
        0x3c => OpenScreen(OpenScreen),
        0x41 => PlayerAbilities(PlayerAbilities),
        0x45 => PlayerCombatKill(PlayerCombatKill),
        0x46 => RemovePlayerInfo(RemovePlayerInfo),
        0x47 => PlayerInfo(PlayerInfo),
        0x49 => PlayerPosition(PlayerPosition),
        0x4e => RemoveEntities(RemoveEntities),
        0x54 => Respawn(Respawn),
        0x55 => EntityHeadRotation(EntityHeadRotation),
        0x60 => CenterChunk(CenterChunk),
        0x61 => ChunkViewDistance(ChunkViewDistance),
        0x63 => DefaultSpawnPosition(DefaultSpawnPosition),
        0x65 => EntityMetadata(EntityMetadata),
        0x67 => EntityVelocity(EntityVelocity),
        0x68 => EntityEquipment(EntityEquipment),
        0x69 => SetExperience(SetExperience),
        0x6a => UpdateHealth(UpdateHealth),
        0x6b => SelectedSlot(SelectedSlot),
        0x73 => TimeUpdate(TimeUpdate),
        0x77 => SoundEffect(SoundEffect),
        0x78 => StartConfiguration(StartConfiguration),
        0x7b => SwingAnimation(SwingAnimation),
        0x7c => SystemChat(SystemChat),
        0x7f => CollectItem(CollectItem),
        0x80 => EntityTeleport(EntityTeleport),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_id_in_different_states_is_valid() {
        assert_unique(&[(State::Handshake, 0), (State::Status, 0)]);
    }

    #[test]
    #[should_panic(expected = "duplicate packet ID")]
    fn duplicate_id_in_same_state_is_rejected() {
        assert_unique(&[(State::Status, 0), (State::Status, 0)]);
    }

    #[test]
    #[should_panic(expected = "packet ID must be non-negative")]
    fn negative_id_is_rejected() {
        assert_unique(&[(State::Status, -1)]);
    }
}
