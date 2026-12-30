//! Vanilla `level.dat` Gzip NBT world metadata persistence
//! (`net.minecraft.world.level.storage.PrimaryLevelData`).

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::core::{BlockPos, MC_VERSION, WORLD_VERSION};
use crate::nbt::{NbtAccounter, NbtCompound, NbtTag, read_auto_named_root, write_gzip_named_root};

use super::error::{Result, WorldError};

const ANVIL_LEVEL_VERSION: i32 = 19133;

/// Persistent world metadata stored in `<world_dir>/level.dat` (Gzip NBT).
#[derive(Debug, Clone, PartialEq)]
pub struct LevelData {
    pub level_name: String,
    pub seed: i64,
    pub game_time: i64,
    pub day_time: i64,
    pub spawn_pos: BlockPos,
    pub spawn_angle: f32,
    pub game_type: u8,
    /// Vanilla difficulty ID: peaceful=0, easy=1, normal=2, hard=3.
    pub difficulty: u8,
    pub hardcore: bool,
    pub last_played_ms: i64,
    pub dragon_killed: bool,
    pub raining: bool,
    pub rain_time: i32,
    pub thundering: bool,
    pub thunder_time: i32,
    /// Vanilla `forgive_dead_players` game rule (default `true`).
    pub forgive_dead_players: bool,
    /// Vanilla `universal_anger` game rule (default `false`).
    pub universal_anger: bool,
    pub mob_griefing: bool,
    pub tnt_explodes: bool,
}

impl Default for LevelData {
    fn default() -> Self {
        Self {
            level_name: "world".to_owned(),
            seed: 0,
            game_time: 0,
            day_time: 1000,
            spawn_pos: BlockPos::new(0, -48, 0),
            spawn_angle: 0.0,
            game_type: 1,  // Creative
            difficulty: 2, // Normal
            hardcore: false,
            last_played_ms: current_epoch_millis(),
            dragon_killed: false,
            raining: false,
            rain_time: 24000,
            thundering: false,
            thunder_time: 36000,
            forgive_dead_players: true,
            universal_anger: false,
            mob_griefing: true,
            tnt_explodes: true,
        }
    }
}

impl LevelData {
    /// Serializes this metadata into vanilla `level.dat`'s outer root compound (`{ Data: { ... } }`).
    pub fn to_nbt(&self) -> NbtCompound {
        let mut version = NbtCompound::new();
        version.insert("Id", NbtTag::Int(WORLD_VERSION));
        version.insert("Name", NbtTag::String(MC_VERSION.to_owned()));
        version.insert("Series", NbtTag::String("main".to_owned()));
        version.insert("Snapshot", NbtTag::Byte(0));

        let mut world_gen = NbtCompound::new();
        world_gen.insert("seed", NbtTag::Long(self.seed));
        world_gen.insert("generate_features", NbtTag::Byte(1));
        world_gen.insert("bonus_chest", NbtTag::Byte(0));

        let mut data = NbtCompound::new();
        data.insert("DataVersion", NbtTag::Int(WORLD_VERSION));
        data.insert("version", NbtTag::Int(ANVIL_LEVEL_VERSION));
        data.insert("Version", NbtTag::Compound(version));
        data.insert("LevelName", NbtTag::String(self.level_name.clone()));
        data.insert("GameType", NbtTag::Int(i32::from(self.game_type)));
        let mut difficulty_settings = NbtCompound::new();
        let difficulty_name = ["peaceful", "easy", "normal", "hard"]
            .get(self.difficulty as usize)
            .copied()
            .unwrap_or("normal");
        difficulty_settings.insert("difficulty", NbtTag::String(difficulty_name.to_owned()));
        difficulty_settings.insert("hardcore", NbtTag::Byte(i8::from(self.hardcore)));
        difficulty_settings.insert("locked", NbtTag::Byte(0));
        data.insert("difficulty_settings", NbtTag::Compound(difficulty_settings));
        data.insert("Time", NbtTag::Long(self.game_time));
        data.insert("DayTime", NbtTag::Long(self.day_time));
        data.insert("LastPlayed", NbtTag::Long(self.last_played_ms));
        data.insert("SpawnX", NbtTag::Int(self.spawn_pos.x));
        data.insert("SpawnY", NbtTag::Int(self.spawn_pos.y));
        data.insert("SpawnZ", NbtTag::Int(self.spawn_pos.z));
        data.insert("SpawnAngle", NbtTag::Float(self.spawn_angle));
        data.insert("hardcore", NbtTag::Byte(i8::from(self.hardcore)));
        data.insert("raining", NbtTag::Byte(i8::from(self.raining)));
        data.insert("rainTime", NbtTag::Int(self.rain_time));
        data.insert("thundering", NbtTag::Byte(i8::from(self.thundering)));
        data.insert("thunderTime", NbtTag::Int(self.thunder_time));
        data.insert("WorldGenSettings", NbtTag::Compound(world_gen));
        let mut dragon_fight = NbtCompound::new();
        dragon_fight.insert("DragonKilled", NbtTag::Byte(i8::from(self.dragon_killed)));
        data.insert("DragonFight", NbtTag::Compound(dragon_fight));
        let mut game_rules = NbtCompound::new();
        game_rules.insert(
            "forgive_dead_players",
            NbtTag::String(self.forgive_dead_players.to_string()),
        );
        game_rules.insert(
            "universal_anger",
            NbtTag::String(self.universal_anger.to_string()),
        );
        game_rules.insert(
            "mob_griefing",
            NbtTag::String(self.mob_griefing.to_string()),
        );
        game_rules.insert(
            "tnt_explodes",
            NbtTag::String(self.tnt_explodes.to_string()),
        );
        data.insert("GameRules", NbtTag::Compound(game_rules));

        let mut root = NbtCompound::new();
        root.insert("Data", NbtTag::Compound(data));
        root
    }

    /// Parses vanilla `level.dat` NBT (`{ Data: { ... } }` or direct `Data` compound).
    pub fn from_nbt(root: &NbtCompound) -> Result<Self> {
        let data = root.get_compound("Data").unwrap_or(root);
        let defaults = Self::default();

        let seed = data
            .get_compound("WorldGenSettings")
            .and_then(|wg| wg.get_long("seed"))
            .or_else(|| data.get_long("RandomSeed"))
            .unwrap_or(defaults.seed);

        let spawn_x = data.get_int("SpawnX").unwrap_or(defaults.spawn_pos.x);
        let spawn_y = data.get_int("SpawnY").unwrap_or(defaults.spawn_pos.y);
        let spawn_z = data.get_int("SpawnZ").unwrap_or(defaults.spawn_pos.z);

        Ok(Self {
            level_name: data
                .get_string("LevelName")
                .map(ToOwned::to_owned)
                .unwrap_or(defaults.level_name),
            seed,
            game_time: data.get_long("Time").unwrap_or(defaults.game_time),
            day_time: data.get_long("DayTime").unwrap_or(defaults.day_time),
            spawn_pos: BlockPos::new(spawn_x, spawn_y, spawn_z),
            spawn_angle: data.get_float("SpawnAngle").unwrap_or(defaults.spawn_angle),
            game_type: data
                .get_int("GameType")
                .map(|v| v.clamp(0, 3) as u8)
                .unwrap_or(defaults.game_type),
            difficulty: data
                .get_compound("difficulty_settings")
                .and_then(|settings| settings.get_string("difficulty"))
                .and_then(|name| match name {
                    "peaceful" => Some(0),
                    "easy" => Some(1),
                    "normal" => Some(2),
                    "hard" => Some(3),
                    _ => None,
                })
                .or_else(|| {
                    data.get_byte("Difficulty")
                        .map(|value| value.clamp(0, 3) as u8)
                })
                .unwrap_or(defaults.difficulty),
            hardcore: data
                .get_compound("difficulty_settings")
                .and_then(|settings| settings.get_byte("hardcore"))
                .or_else(|| data.get_byte("hardcore"))
                .unwrap_or(0)
                != 0,
            last_played_ms: data
                .get_long("LastPlayed")
                .unwrap_or(defaults.last_played_ms),
            dragon_killed: data
                .get_compound("DragonFight")
                .and_then(|df| df.get_byte("DragonKilled"))
                .unwrap_or(0)
                != 0,
            raining: data.get_byte("raining").unwrap_or(0) != 0,
            rain_time: data.get_int("rainTime").unwrap_or(defaults.rain_time),
            thundering: data.get_byte("thundering").unwrap_or(0) != 0,
            thunder_time: data.get_int("thunderTime").unwrap_or(defaults.thunder_time),
            forgive_dead_players: parse_game_rule_bool(
                data,
                "forgive_dead_players",
                "forgiveDeadPlayers",
            )
            .unwrap_or(defaults.forgive_dead_players),
            mob_griefing: parse_game_rule_bool(data, "mob_griefing", "mobGriefing")
                .unwrap_or(defaults.mob_griefing),
            tnt_explodes: parse_game_rule_bool(data, "tnt_explodes", "tntExplodes")
                .unwrap_or(defaults.tnt_explodes),
            universal_anger: parse_game_rule_bool(data, "universal_anger", "universalAnger")
                .unwrap_or(defaults.universal_anger),
        })
    }

    /// Loads `level.dat` from disk (auto-detecting Gzip/Zlib/uncompressed NBT).
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let bytes = fs::read(path.as_ref())?;
        let (_, tag) = read_auto_named_root(&bytes, &mut NbtAccounter::unlimited())?;
        let NbtTag::Compound(root) = tag else {
            return Err(WorldError::InvalidAnvilNbt(
                "level.dat root tag must be a compound".to_owned(),
            ));
        };
        Self::from_nbt(&root)
    }

    /// Loads `level.dat` if it exists, otherwise initializes with `default_data` and writes it.
    pub fn load_or_create(path: impl AsRef<Path>, default_data: Self) -> Result<Self> {
        let path = path.as_ref();
        if path.exists() {
            Self::load(path)
        } else {
            default_data.save(path)?;
            Ok(default_data)
        }
    }

    /// Atomically writes `level.dat` as Gzip NBT with vanilla `level.dat_new` / `level.dat_old` rotation.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let mut updated = self.clone();
        updated.last_played_ms = current_epoch_millis();

        let buf = write_gzip_named_root("", &NbtTag::Compound(updated.to_nbt()))?;

        let new_path = path.with_file_name("level.dat_new");
        let old_path = path.with_file_name("level.dat_old");
        fs::write(&new_path, &buf)?;
        if path.exists() {
            let _ = fs::remove_file(&old_path);
            fs::rename(path, &old_path)?;
        }
        fs::rename(&new_path, path)?;
        Ok(())
    }
}

fn parse_game_rule_bool(data: &NbtCompound, key: &str, legacy_key: &str) -> Option<bool> {
    let rules = data
        .get_compound("game_rules")
        .or_else(|| data.get_compound("GameRules"))?;
    for name in [key, legacy_key] {
        match rules.get(name) {
            Some(NbtTag::String(s)) => match s.as_str() {
                "true" => return Some(true),
                "false" => return Some(false),
                _ => {}
            },
            Some(NbtTag::Byte(b)) => return Some(*b != 0),
            _ => {}
        }
    }
    None
}

fn current_epoch_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn level_dat_gzip_nbt_roundtrip_and_backup_rotation() {
        let dir = std::env::temp_dir().join(format!("zcraft_leveldat_{}", Uuid::new_v4().simple()));
        let path = dir.join("level.dat");

        let original = LevelData {
            level_name: "ZCraftTest".to_owned(),
            seed: -987654321012345,
            game_time: 12_345,
            day_time: 6_000,
            spawn_pos: BlockPos::new(16, 72, -32),
            spawn_angle: 90.0,
            game_type: 0,
            difficulty: 3,
            hardcore: true,
            last_played_ms: 0,
            dragon_killed: true,
            forgive_dead_players: false,
            universal_anger: true,
            mob_griefing: false,
            ..LevelData::default()
        };
        original.save(&path).unwrap();
        assert!(path.exists());

        // Verify vanilla Gzip magic header (0x1F, 0x8B) and DataVersion = 5023
        let raw = fs::read(&path).unwrap();
        assert_eq!(&raw[..2], &[0x1F, 0x8B]);
        let (_, root_tag) = read_auto_named_root(&raw, &mut NbtAccounter::unlimited()).unwrap();
        let NbtTag::Compound(root) = root_tag else {
            panic!("expected compound root");
        };
        let data = root.get_compound("Data").unwrap();
        assert_eq!(data.get_int("DataVersion"), Some(WORLD_VERSION));
        assert_eq!(
            data.get_compound("Version")
                .and_then(|v| v.get_string("Name")),
            Some(MC_VERSION)
        );

        let loaded = LevelData::load(&path).unwrap();
        assert_eq!(loaded.level_name, original.level_name);
        assert_eq!(loaded.seed, original.seed);
        assert_eq!(loaded.game_time, original.game_time);
        assert_eq!(loaded.day_time, original.day_time);
        assert_eq!(loaded.spawn_pos, original.spawn_pos);
        assert_eq!(loaded.spawn_angle, original.spawn_angle);
        assert_eq!(loaded.game_type, original.game_type);
        assert_eq!(loaded.hardcore, original.hardcore);
        assert_eq!(loaded.forgive_dead_players, original.forgive_dead_players);
        assert_eq!(loaded.mob_griefing, original.mob_griefing);
        assert_eq!(loaded.universal_anger, original.universal_anger);
        assert!(loaded.last_played_ms > 0);

        // Second save creates level.dat_old backup
        let mut updated = loaded;
        updated.day_time = 18_000;
        updated.save(&path).unwrap();
        assert!(dir.join("level.dat_old").exists());
        assert_eq!(LevelData::load(&path).unwrap().day_time, 18_000);

        let _ = fs::remove_dir_all(&dir);
    }
}
