//! Player persistence in `<world>/playerdata/<uuid>.dat` (gzip NBT, vanilla-shaped keys).
//!
//! Saved when a player leaves and on shutdown, restored on join. Only state that survives a
//! restart is stored: position, rotation, dimension, health/food, game mode, and inventory.

use std::path::PathBuf;

use uuid::Uuid;

use crate::core::Vec3;
use crate::entity::{Entity, EntityId, GameMode, ItemStack, PLAYER_INVENTORY_SLOTS};
use crate::nbt::{NbtAccounter, NbtCompound, NbtTag, read_auto_named_root, write_gzip_named_root};

use super::ServerLevel;

impl ServerLevel {
    /// `<world>/playerdata` directory, when disk persistence is enabled.
    pub(super) fn player_data_dir(&self) -> Option<PathBuf> {
        let world = self.level_dat_path.as_ref()?.parent()?;
        Some(world.join("playerdata"))
    }

    fn player_data_path(&self, uuid: Uuid) -> Option<PathBuf> {
        self.player_data_dir()
            .map(|dir| dir.join(format!("{uuid}.dat")))
    }

    /// Writes the player's state to `playerdata/<uuid>.dat`.
    pub(super) fn save_player(&self, entity_id: EntityId) {
        let Some(entity) = self.entities.get(&entity_id) else {
            return;
        };
        let Some(player) = entity.player.as_ref() else {
            return;
        };
        let Some(path) = self.player_data_path(entity.uuid) else {
            return;
        };

        let mut tag = NbtCompound::new();
        let (hi, lo) = entity.uuid.as_u64_pair();
        tag.insert(
            "UUID",
            NbtTag::IntArray(vec![
                (hi >> 32) as i32,
                hi as i32,
                (lo >> 32) as i32,
                lo as i32,
            ]),
        );
        let p = entity.transform.position;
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
            NbtTag::List(vec![
                NbtTag::Float(entity.transform.yaw),
                NbtTag::Float(entity.transform.pitch),
            ]),
        );
        tag.insert("Dimension", NbtTag::String(entity.dimension.clone()));
        if let Some(living) = &entity.living {
            tag.insert("Health", NbtTag::Float(living.health));
            tag.insert("foodLevel", NbtTag::Int(living.food));
            tag.insert("foodSaturationLevel", NbtTag::Float(living.saturation));
            tag.insert("FallDistance", NbtTag::Double(living.fall_distance));
        }
        tag.insert("playerGameType", NbtTag::Int(player.game_mode as i32));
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

        let Some(dir) = path.parent() else {
            return;
        };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        if let Ok(bytes) = write_gzip_named_root("", &NbtTag::Compound(tag)) {
            let _ = std::fs::write(&path, bytes);
        }
    }

    /// Applies `playerdata/<uuid>.dat` to a freshly joined player, if it exists.
    pub(super) fn load_player(&self, entity: &mut Entity) {
        let Some(path) = self.player_data_path(entity.uuid) else {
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
        if root.get_string("Dimension") == Some(entity.dimension.as_str())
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
            entity.transform.position = Vec3::new(coords[0], coords[1], coords[2]);
            if let Some(rotation) = root.get_list("Rotation").filter(|l| l.len() == 2) {
                entity.transform.yaw = nbt_float(&rotation[0]);
                entity.transform.pitch = nbt_float(&rotation[1]);
            }
        }

        if let Some(living) = entity.living.as_mut() {
            if let Some(NbtTag::Float(health)) = root.get("Health") {
                living.health = health.clamp(0.0, living.max_health);
                living.dead = living.health <= 0.0;
            }
            living.food = root.get_int("foodLevel").unwrap_or(living.food);
            if let Some(NbtTag::Float(saturation)) = root.get("foodSaturationLevel") {
                living.saturation = *saturation;
            }
            living.fall_distance = root
                .get("FallDistance")
                .map(|t| match t {
                    NbtTag::Double(v) => *v,
                    NbtTag::Float(v) => f64::from(*v),
                    _ => 0.0,
                })
                .unwrap_or(0.0);
        }

        let Some(player) = entity.player.as_mut() else {
            return;
        };
        if let Some(mode) = root.get_int("playerGameType") {
            player.game_mode = match mode {
                1 => GameMode::Creative,
                2 => GameMode::Adventure,
                3 => GameMode::Spectator,
                _ => GameMode::Survival,
            };
        }
        if let Some(slot) = root.get_int("SelectedItemSlot") {
            player.inventory.selected_hotbar = (slot.clamp(0, 8)) as u8;
        }
        if let Some(items) = root.get_list("Inventory") {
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
        player.current_chunk = entity.transform.position.block_pos().chunk_pos();
    }

    /// Saves every online player (called on shutdown).
    pub(super) fn save_all_players(&self) {
        let ids: Vec<EntityId> = self
            .entities
            .values()
            .filter(|e| e.player.is_some())
            .map(|e| e.id)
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

    use tokio::sync::{mpsc, watch};

    use super::*;
    use crate::server::tick::TickMetrics;
    use crate::world::{ChunkManager, LevelData, SuperflatGenerator};

    #[tokio::test]
    async fn player_state_survives_save_and_reload() {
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
        let (tx, _rx) = mpsc::unbounded_channel();
        level.handle_player_join(1, uuid, "tester".to_owned(), Vec::new(), 4, tx);
        {
            let entity = level.entities.get_mut(&1).unwrap();
            entity.transform.position = Vec3::new(12.5, -40.0, -7.5);
            entity.transform.yaw = 90.0;
            if let Some(living) = entity.living.as_mut() {
                living.health = 7.0;
                living.food = 11;
            }
            if let Some(player) = entity.player.as_mut() {
                player.game_mode = GameMode::Survival;
                player.inventory.selected_hotbar = 3;
                player
                    .inventory
                    .set(9, ItemStack::from_name("minecraft:diamond", 5).unwrap());
            }
        }
        level.save_player(1);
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
        let (tx, _rx) = mpsc::unbounded_channel();
        level.handle_player_join(1, uuid, "tester".to_owned(), Vec::new(), 4, tx);

        let entity = &level.entities[&1];
        assert_eq!(entity.transform.position, Vec3::new(12.5, -40.0, -7.5));
        assert_eq!(entity.transform.yaw, 90.0);
        assert_eq!(entity.living.as_ref().unwrap().health, 7.0);
        assert_eq!(entity.living.as_ref().unwrap().food, 11);
        let player = entity.player.as_ref().unwrap();
        assert_eq!(player.game_mode, GameMode::Survival);
        assert_eq!(player.inventory.selected_hotbar, 3);
        assert_eq!(player.inventory.get(9).count, 5);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
