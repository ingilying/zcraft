//! Player persistence in `<world>/playerdata/<uuid>.dat` (gzip NBT, vanilla-shaped keys).
//!
//! Saved when a player leaves and on shutdown, restored on join. Only state that survives a
//! restart is stored: position, rotation, dimension, health/food, game mode, and inventory.

use std::path::{Path, PathBuf};

use tracing::warn;
use uuid::Uuid;

use crate::core::Vec3;
use crate::entity::{
    AbilitySpeeds, EntityId, EntityIdentity, GameMode, ItemStack, LivingStats,
    PLAYER_INVENTORY_SLOTS, PlayerBundle, PlayerState, Transform,
};
use crate::nbt::{NbtAccounter, NbtCompound, NbtTag, read_auto_named_root, write_gzip_named_root};

use super::ServerLevel;

/// Minimal saved player state read before `PLAY_CB_LOGIN` so initial login, position,
/// abilities, and chunk streaming match the player's saved dimension and coordinates.
#[derive(Debug, Clone)]
pub struct SavedJoinState {
    pub dimension: String,
    pub position: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub game_mode: GameMode,
    pub ability_speeds: AbilitySpeeds,
    pub flying: bool,
}

fn read_abilities(root: &NbtCompound, mode: GameMode) -> (AbilitySpeeds, bool) {
    let mut speeds = AbilitySpeeds::default();
    let mut flying = mode == GameMode::Spectator;
    if let Some(abilities) = root.get_compound("abilities") {
        if let Some(walk) = abilities.get_float("walkSpeed").filter(|s| s.is_finite()) {
            speeds.walk = walk;
        }
        if let Some(fly) = abilities.get_float("flySpeed").filter(|s| s.is_finite()) {
            speeds.fly = fly;
        }
        if mode == GameMode::Creative {
            flying = abilities.get_byte("flying").unwrap_or(0) != 0;
        }
    }
    (speeds, flying)
}

/// Peeks `<player_data_dir>/<uuid>.dat` to extract saved dimension, position, rotation, and game mode.
pub fn peek_saved_player_join_state(player_data_dir: &Path, uuid: Uuid) -> Option<SavedJoinState> {
    let path = player_data_dir.join(format!("{uuid}.dat"));
    let bytes = std::fs::read(&path).ok()?;
    let (_, NbtTag::Compound(root)) =
        read_auto_named_root(&bytes, &mut NbtAccounter::unlimited()).ok()?
    else {
        return None;
    };
    let dimension = root
        .get_string("Dimension")
        .unwrap_or(crate::world::DIM_OVERWORLD)
        .to_owned();
    let pos_list = root.get_list("Pos").filter(|l| l.len() == 3)?;
    let coords: Vec<f64> = pos_list
        .iter()
        .map(|t| match t {
            NbtTag::Double(v) => *v,
            NbtTag::Float(v) => f64::from(*v),
            _ => 0.0,
        })
        .collect();
    let (yaw, pitch) = root
        .get_list("Rotation")
        .filter(|l| l.len() == 2)
        .map(|r| (nbt_float(&r[0]), nbt_float(&r[1])))
        .unwrap_or((0.0, 0.0));
    let game_mode = match root.get_int("playerGameType") {
        Some(0) => GameMode::Survival,
        Some(2) => GameMode::Adventure,
        Some(3) => GameMode::Spectator,
        _ => GameMode::Creative,
    };
    let (ability_speeds, flying) = read_abilities(&root, game_mode);
    Some(SavedJoinState {
        ability_speeds,
        flying,
        dimension,
        position: Vec3::new(coords[0], coords[1], coords[2]),
        yaw,
        pitch,
        game_mode,
    })
}

impl ServerLevel {
    /// `<world>/playerdata` directory, when disk persistence is enabled.
    pub(super) fn player_data_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.player_data_dir {
            return Some(dir.clone());
        }
        let world = self.level_dat_path.as_ref()?.parent()?;
        Some(world.join("playerdata"))
    }

    fn player_data_path(&self, uuid: Uuid) -> Option<PathBuf> {
        self.player_data_dir()
            .map(|dir| dir.join(format!("{uuid}.dat")))
    }

    /// Writes the player's state to `playerdata/<uuid>.dat`.
    pub(super) fn save_player(&self, entity_id: EntityId) {
        let mut q = self.entities.query_one::<(
            &EntityIdentity,
            &Transform,
            Option<&LivingStats>,
            &PlayerState,
        )>(entity_id);
        let Ok((ident, tf, living_opt, player)) = q.get() else {
            return;
        };
        let Some(path) = self.player_data_path(ident.uuid) else {
            return;
        };

        let mut tag = NbtCompound::new();
        let (hi, lo) = ident.uuid.as_u64_pair();
        tag.insert(
            "UUID",
            NbtTag::IntArray(vec![
                (hi >> 32) as i32,
                hi as i32,
                (lo >> 32) as i32,
                lo as i32,
            ]),
        );
        let p = tf.position;
        tag.insert(
            "Pos",
            NbtTag::List(vec![
                NbtTag::Double(p.x),
                NbtTag::Double(p.y),
                NbtTag::Double(p.z),
            ]),
        );
        tag.insert(
            "Rotation",
            NbtTag::List(vec![NbtTag::Float(tf.yaw), NbtTag::Float(tf.pitch)]),
        );
        tag.insert("Dimension", NbtTag::String(ident.dimension.clone()));
        if let Some(living) = living_opt {
            tag.insert("Health", NbtTag::Float(living.health));
            tag.insert("foodLevel", NbtTag::Int(living.food));
            tag.insert("foodSaturationLevel", NbtTag::Float(living.saturation));
            tag.insert("foodExhaustionLevel", NbtTag::Float(living.exhaustion));
            tag.insert("FallDistance", NbtTag::Double(living.fall_distance));
        }
        tag.insert("XpLevel", NbtTag::Int(player.xp_level));
        tag.insert("XpP", NbtTag::Float(player.xp_progress));
        tag.insert("XpTotal", NbtTag::Int(player.total_xp));
        tag.insert("XpSeed", NbtTag::Int(player.xp_seed));
        if let Some((ref rdim, rpos, rangle)) = player.respawn_point {
            tag.insert("SpawnX", NbtTag::Int(rpos.x));
            tag.insert("SpawnY", NbtTag::Int(rpos.y));
            tag.insert("SpawnZ", NbtTag::Int(rpos.z));
            tag.insert("SpawnDimension", NbtTag::String(rdim.clone()));
            tag.insert("SpawnAngle", NbtTag::Float(rangle));
        }
        let effects: Vec<NbtTag> = player
            .effects
            .iter()
            .filter_map(|effect| {
                let name =
                    crate::core::GameplayTables::global().mob_effect_name(effect.effect_id)?;
                let mut c = NbtCompound::new();
                // Vanilla 26.3 MobEffectInstance codec keys.
                c.insert("id", NbtTag::String(name.to_owned()));
                c.insert("amplifier", NbtTag::Byte(effect.amplifier as i8));
                c.insert("duration", NbtTag::Int(effect.duration));
                c.insert("ambient", NbtTag::Byte(i8::from(effect.flags & 1 != 0)));
                c.insert(
                    "show_particles",
                    NbtTag::Byte(i8::from(effect.flags & 2 != 0)),
                );
                c.insert("show_icon", NbtTag::Byte(i8::from(effect.flags & 4 != 0)));
                Some(NbtTag::Compound(c))
            })
            .collect();
        tag.insert("active_effects", NbtTag::List(effects));
        let mut abilities = NbtCompound::new();
        abilities.insert("walkSpeed", NbtTag::Float(player.ability_speeds.walk));
        abilities.insert("flySpeed", NbtTag::Float(player.ability_speeds.fly));
        abilities.insert("flying", NbtTag::Byte(i8::from(player.flying)));
        tag.insert("abilities", NbtTag::Compound(abilities));
        tag.insert(
            "current_impulse_context_reset_grace_time",
            NbtTag::Int(player.post_impulse_grace_ticks.min(i32::MAX as u32) as i32),
        );
        tag.insert("playerGameType", NbtTag::Int(player.game_mode as i32));
        for (key, bird) in super::parrot_ai::SHOULDERS.iter().zip(&player.shoulders) {
            if let Some(bird) = bird {
                tag.insert(*key, NbtTag::Compound((**bird).clone()));
            }
        }
        tag.insert(
            "SelectedItemSlot",
            NbtTag::Int(i32::from(player.inventory.selected_hotbar)),
        );

        let mut items = Vec::new();
        for (slot, stack) in player.inventory.slots().iter().enumerate() {
            if stack.is_empty() {
                continue;
            }
            let mut entry = stack.to_nbt();
            entry.insert("Slot", NbtTag::Byte(slot as i8));
            items.push(NbtTag::Compound(entry));
        }
        tag.insert("Inventory", NbtTag::List(items));

        let mut ender = Vec::new();
        for (slot, stack) in player.ender_items.iter().enumerate() {
            if stack.is_empty() {
                continue;
            }
            let mut entry = stack.to_nbt();
            entry.insert("Slot", NbtTag::Byte(slot as i8));
            ender.push(NbtTag::Compound(entry));
        }
        tag.insert("EnderItems", NbtTag::List(ender));

        let Some(dir) = path.parent() else {
            return;
        };
        if let Err(e) = std::fs::create_dir_all(dir) {
            warn!(path = %dir.display(), error = %e, "failed to create playerdata directory");
            return;
        }
        match write_gzip_named_root("", &NbtTag::Compound(tag)) {
            Ok(bytes) => {
                let tmp_path = path.with_extension("dat.tmp");
                if let Err(e) = std::fs::write(&tmp_path, bytes) {
                    warn!(path = %tmp_path.display(), error = %e, "failed to write temp playerdata file");
                    return;
                }
                if let Err(e) = std::fs::rename(&tmp_path, &path) {
                    warn!(path = %path.display(), error = %e, "failed to commit playerdata file");
                    let _ = std::fs::remove_file(&tmp_path);
                }
            }
            Err(e) => {
                warn!(path = %path.display(), error = %e, "failed to serialize playerdata NBT");
            }
        }
    }

    /// Applies `playerdata/<uuid>.dat` to a freshly constructed player bundle, if it exists.
    pub(super) fn load_player(&self, bundle: &mut PlayerBundle) {
        let Some(path) = self.player_data_path(bundle.identity.uuid) else {
            return;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        let Ok((_, NbtTag::Compound(root))) =
            read_auto_named_root(&bytes, &mut NbtAccounter::unlimited())
        else {
            return;
        };

        // Position only when the saved dimension matches; otherwise keep the spawn dimension
        if root.get_string("Dimension") == Some(bundle.identity.dimension.as_str())
            && let Some(pos) = root.get_list("Pos").filter(|l| l.len() == 3)
        {
            let coords: Vec<f64> = pos
                .iter()
                .map(|t| match t {
                    NbtTag::Double(v) => *v,
                    NbtTag::Float(v) => f64::from(*v),
                    _ => 0.0,
                })
                .collect();
            bundle.transform.position = Vec3::new(coords[0], coords[1], coords[2]);
            if let Some(rotation) = root.get_list("Rotation").filter(|l| l.len() == 2) {
                bundle.transform.yaw = nbt_float(&rotation[0]);
                bundle.transform.pitch = nbt_float(&rotation[1]);
            }
        }

        let living = &mut bundle.living;
        if let Some(NbtTag::Float(health)) = root.get("Health") {
            living.health = health.clamp(0.0, living.max_health);
            living.dead = living.health <= 0.0;
        }
        living.food = root.get_int("foodLevel").unwrap_or(living.food);
        if let Some(NbtTag::Float(saturation)) = root.get("foodSaturationLevel") {
            living.saturation = *saturation;
        }
        if let Some(NbtTag::Float(exhaustion)) = root.get("foodExhaustionLevel") {
            living.exhaustion = *exhaustion;
        }
        living.fall_distance = root
            .get("FallDistance")
            .map(|t| match t {
                NbtTag::Double(v) => *v,
                NbtTag::Float(v) => f64::from(*v),
                _ => 0.0,
            })
            .unwrap_or(0.0);

        let player = &mut *bundle.player;
        if let Some(mode) = root.get_int("playerGameType") {
            player.game_mode = match mode {
                1 => GameMode::Creative,
                2 => GameMode::Adventure,
                3 => GameMode::Spectator,
                _ => GameMode::Survival,
            };
        }
        let (speeds, flying) = read_abilities(&root, player.game_mode);
        player.ability_speeds = speeds;
        player.post_impulse_grace_ticks = root
            .get_int("current_impulse_context_reset_grace_time")
            .unwrap_or(0)
            .max(0) as u32;
        player.flying = flying;
        for (key, slot) in super::parrot_ai::SHOULDERS
            .iter()
            .zip(&mut player.shoulders)
        {
            if let Some(NbtTag::Compound(tag)) = root.get(key)
                && tag.get_string("id") == Some("minecraft:parrot")
            {
                *slot = Some(Box::new(tag.clone()));
            }
        }
        if let Some(slot) = root.get_int("SelectedItemSlot") {
            player.inventory.selected_hotbar = (slot.clamp(0, 8)) as u8;
        }
        player.xp_level = root.get_int("XpLevel").unwrap_or(0);
        player.xp_progress = root.get_float("XpP").unwrap_or(0.0);
        player.total_xp = root.get_int("XpTotal").unwrap_or(0);
        player.xp_seed = root.get_int("XpSeed").unwrap_or(0);
        if let (Some(sx), Some(sy), Some(sz)) = (
            root.get_int("SpawnX"),
            root.get_int("SpawnY"),
            root.get_int("SpawnZ"),
        ) {
            let sdim = root
                .get_string("SpawnDimension")
                .unwrap_or("minecraft:overworld")
                .to_owned();
            let sangle = root.get_float("SpawnAngle").unwrap_or(0.0);
            player.respawn_point = Some((sdim, crate::core::BlockPos::new(sx, sy, sz), sangle));
        }
        if let Some(list) = root.get_list("active_effects") {
            player.effects.clear();
            for entry in list {
                let NbtTag::Compound(c) = entry else {
                    continue;
                };
                let Some(id) = c.get_string("id").or_else(|| c.get_string("Id")) else {
                    continue;
                };
                let Some(effect_id) = crate::core::GameplayTables::global().mob_effect_id(id)
                else {
                    continue;
                };
                let mut flags = 0u8;
                if c.get_byte("ambient").unwrap_or(0) != 0 {
                    flags |= 1;
                }
                if c.get_byte("show_particles").unwrap_or(1) != 0 {
                    flags |= 2;
                }
                if c.get_byte("show_icon").unwrap_or(1) != 0 {
                    flags |= 4;
                }
                player.effects.push(crate::entity::ActiveEffect {
                    effect_id,
                    duration: c
                        .get_int("duration")
                        .or_else(|| c.get_int("Duration"))
                        .unwrap_or(0),
                    amplifier: c
                        .get_byte("amplifier")
                        .map(i32::from)
                        .or_else(|| c.get_int("Amplifier"))
                        .unwrap_or(0),
                    flags,
                });
            }
        }
        if let Some(items) = root.get_list("Inventory") {
            for slot in 0..PLAYER_INVENTORY_SLOTS {
                player.inventory.set(slot, ItemStack::empty());
            }
            for entry in items {
                let NbtTag::Compound(c) = entry else {
                    continue;
                };
                let Some(slot) = c.get_byte("Slot") else {
                    continue;
                };
                let Ok(slot) = usize::try_from(slot) else {
                    continue;
                };
                if slot >= PLAYER_INVENTORY_SLOTS {
                    continue;
                }
                if let Some(stack) = ItemStack::from_nbt(c) {
                    player.inventory.set(slot, stack);
                }
            }
        }
        if let Some(ender_items) = root.get_list("EnderItems") {
            for item in player.ender_items.iter_mut().take(27) {
                *item = ItemStack::empty();
            }
            for entry in ender_items {
                let NbtTag::Compound(c) = entry else {
                    continue;
                };
                let Some(slot) = c.get_byte("Slot") else {
                    continue;
                };
                let Ok(slot) = usize::try_from(slot) else {
                    continue;
                };
                if slot < 27
                    && let Some(stack) = ItemStack::from_nbt(c)
                {
                    player.ender_items[slot] = stack;
                }
            }
        }
        player.current_chunk = bundle.transform.position.block_pos().chunk_pos();
    }

    /// Saves every online player (called on shutdown).
    pub(in crate::server) fn save_all_players(&self) {
        let ids: Vec<EntityId> = self
            .entities
            .query::<hecs::With<&EntityIdentity, &PlayerState>>()
            .iter()
            .map(|ident| ident.id)
            .collect();
        for id in ids {
            self.save_player(id);
        }
    }
}

fn nbt_float(tag: &NbtTag) -> f32 {
    match tag {
        NbtTag::Float(v) => *v,
        NbtTag::Double(v) => *v as f32,
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicI32;

    use tokio::sync::watch;

    use super::*;
    use crate::server::level::outbound_channel;
    use crate::server::tick::TickMetrics;
    use crate::world::{ChunkManager, LevelData, SuperflatGenerator};

    #[tokio::test]
    async fn player_state_survives_save_and_reload() {
        use crate::protocol::{PacketReader, packets::ids};
        let first = ItemStack::from_name("minecraft:apple", 4).unwrap();
        let held = ItemStack::from_name("minecraft:iron_sword", 1).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "zcraft_playerdata_{}_{}",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let (shutdown_tx, _) = watch::channel(false);
        let (mut level, _handle) = ServerLevel::new(
            chunks,
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(1000)),
            shutdown_tx,
        );
        level.apply_level_data(LevelData::default(), Some(dir.join("level.dat")));

        let uuid = Uuid::new_v4();
        let (tx, _rx) = outbound_channel();
        level.handle_player_join(1, uuid, "tester".to_owned(), Vec::new(), 4, tx);
        {
            let (tf, living, player) = level
                .entities
                .query_one_mut::<(&mut Transform, &mut LivingStats, &mut PlayerState)>(1)
                .unwrap();
            tf.position = Vec3::new(12.5, -40.0, -7.5);
            tf.yaw = 90.0;
            living.health = 7.0;
            living.food = 11;
            player.game_mode = GameMode::Survival;
            player.ability_speeds = AbilitySpeeds {
                walk: 0.2,
                fly: 0.125,
            };
            let mut shoulder = NbtCompound::new();
            shoulder.insert("id", NbtTag::String("minecraft:parrot".to_owned()));
            shoulder.insert("Variant", NbtTag::Int(4));
            player.shoulders[1] = Some(Box::new(shoulder));
            player.post_impulse_grace_ticks = 12;
            player.inventory.set(36, first.clone());
            player.inventory.set(39, held.clone());
            player
                .inventory
                .set(9, ItemStack::from_name("minecraft:diamond", 5).unwrap());
        }
        level.handle_select_slot(1, 3);
        level.handle_player_leave(1);
        assert!(dir.join("playerdata").join(format!("{uuid}.dat")).exists());

        // Fresh level, same world dir: the player comes back with the saved state
        let chunks = Arc::new(ChunkManager::in_memory(Arc::new(
            SuperflatGenerator::default(),
        )));
        let (shutdown_tx, _) = watch::channel(false);
        let (mut level, _handle) = ServerLevel::new(
            chunks,
            Arc::new(TickMetrics::default()),
            Arc::new(AtomicI32::new(1000)),
            shutdown_tx,
        );
        level.apply_level_data(LevelData::default(), Some(dir.join("level.dat")));
        let (tx, mut rx) = outbound_channel();
        level.handle_player_join(1, uuid, "tester".to_owned(), Vec::new(), 4, tx);

        // The client applies main-hand equipment to whichever slot is selected
        // when the packet arrives. Verify the wire order as well as saved state.
        let mut selected = 0;
        let mut received_hand = false;
        while let Ok(packet) = rx.try_recv() {
            match packet.id {
                ids::PLAY_CB_SET_HELD_SLOT => {
                    selected = PacketReader::new(&packet.body).read_varint().unwrap();
                }
                ids::PLAY_CB_SET_EQUIPMENT => {
                    assert_eq!(selected, 3);
                    let mut r = PacketReader::new(&packet.body);
                    assert_eq!(r.read_varint().unwrap(), 1);
                    assert_eq!(r.read_u8().unwrap() & 0x7f, 0);
                    assert_eq!(ItemStack::decode_network_trusted(&mut r).unwrap(), held);
                    received_hand = true;
                }
                _ => {}
            }
        }
        assert!(received_hand);

        let tf = level.entities.transform(1).unwrap();
        assert_eq!(tf.position, Vec3::new(12.5, -40.0, -7.5));
        assert_eq!(tf.yaw, 90.0);
        let living = level.entities.living(1).unwrap();
        assert_eq!(living.health, 7.0);
        assert_eq!(living.food, 11);
        let player = level.entities.player(1).unwrap();
        assert_eq!(player.game_mode, GameMode::Survival);
        let saved = peek_saved_player_join_state(&dir.join("playerdata"), uuid).unwrap();
        assert_eq!(
            player.ability_speeds,
            AbilitySpeeds {
                walk: 0.2,
                fly: 0.125
            }
        );
        assert_eq!(saved.ability_speeds, player.ability_speeds);
        assert_eq!(player.post_impulse_grace_ticks, 12);
        assert!(player.shoulders[0].is_none());
        assert_eq!(
            player.shoulders[1].as_ref().unwrap().get_int("Variant"),
            Some(4)
        );
        assert_eq!(player.inventory.selected_hotbar, 3);
        assert_eq!(player.inventory.get(36), &first);
        assert_eq!(player.inventory.held_item(), &held);
        assert_eq!(player.inventory.get(9).count, 5);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
