//! Layered server and per-dimension configuration (`zcraft.toml`).
//!
//! Mirrors Paper's two-tier configuration model (`paper-global.yml` + `paper-world-defaults.yml`
//! with per-world overrides).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::auth::DEFAULT_SESSION_SERVER_URL;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("config I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("failed to parse TOML config: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("failed to serialize TOML config: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Terrain generator preset selectable per world in `zcraft.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GeneratorKind {
    #[default]
    Superflat,
    Void,
    Noise,
}

/// Paper-style Anti-Xray configuration (`io.papermc.paper.antixray`).
pub use crate::world::anti_xray::AntiXrayConfig;

/// Paper-style Anti-Xray engine mode.
pub use crate::world::anti_xray::AntiXrayMode;

/// Paper/Spigot Entity Activation Range (EAR) distances in blocks, behavior toggles,
/// and per-chunk entity cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EntityActivationConfig {
    pub monsters: u32,
    pub animals: u32,
    pub raiders: u32,
    pub villagers: u32,
    pub water: u32,
    pub flying_monsters: u32,
    pub misc: u32,
    pub items: u32,
    /// Spigot `entity-activation-range.ignore-spectators` (default `false`).
    pub ignore_spectators: bool,
    /// Spigot `entity-activation-range.tick-inactive-villagers` (default `true`).
    pub tick_inactive_villagers: bool,
    /// Maximum non-player entities per chunk; `0` disables the cap. New spawns are refused
    /// once a chunk is full.
    pub max_entities_per_chunk: u32,
}

impl Default for EntityActivationConfig {
    fn default() -> Self {
        Self {
            monsters: 32,
            animals: 32,
            raiders: 64,
            villagers: 32,
            water: 16,
            flying_monsters: 32,
            misc: 16,
            items: 16,
            ignore_spectators: false,
            tick_inactive_villagers: true,
            max_entities_per_chunk: 0,
        }
    }
}

/// Global `[server]` section of `zcraft.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalServerConfig {
    pub bind_addr: SocketAddr,
    pub motd: String,
    pub max_players: u32,
    pub compression_threshold: Option<usize>,
    pub online_mode: bool,
    pub default_game_mode: crate::entity::GameMode,
    pub session_server_url: String,
    /// Root world directory containing `level.dat` and `region/`. `None` keeps world in memory.
    pub world_dir: Option<PathBuf>,
    /// Optional explicit Minecraft datapack `data/` directory for loading `.nbt` structure templates.
    pub datapack_dir: Option<PathBuf>,
    /// Cache directory for runtime-downloaded official Mojang `server.jar` and extracted `data/`.
    pub vanilla_cache_dir: PathBuf,
    /// When `true` and `datapack_dir` is unset, ZCraft downloads Mojang's official `server.jar`
    /// at startup (verified via SHA-1) and extracts vanilla worldgen/structure data automatically.
    pub auto_download_vanilla_data: bool,
    pub enforce_op: bool,
    pub ops: Vec<String>,
    /// Seconds with zero online players before the server autosaves and pauses world ticking (`0` disables).
    pub pause_when_empty_seconds: u64,
}

impl Default for GlobalServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: "0.0.0.0:25565".parse().unwrap(),
            motd: "ZCraft Rust Server (MC 26.3)".to_owned(),
            max_players: 100,
            compression_threshold: Some(256),
            online_mode: true,
            default_game_mode: crate::entity::GameMode::Survival,
            session_server_url: DEFAULT_SESSION_SERVER_URL.to_owned(),
            world_dir: Some(PathBuf::from("world")),
            datapack_dir: None,
            vanilla_cache_dir: PathBuf::from(".zcraft/vanilla"),
            auto_download_vanilla_data: true,
            enforce_op: false,
            ops: Vec::new(),
            pause_when_empty_seconds: 60,
        }
    }
}

/// Limits per ServerLevel simulation tick. Zero pauses new work of that kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiBudget {
    pub max_path_searches: usize,
    pub max_stroll_starts: usize,
}

impl Default for AiBudget {
    fn default() -> Self {
        Self {
            max_path_searches: 24,
            max_stroll_starts: 160,
        }
    }
}

impl AiBudget {
    pub const UNLIMITED: Self = Self {
        max_path_searches: usize::MAX,
        max_stroll_starts: usize::MAX,
    };
}

/// `[world_defaults]` section of `zcraft.toml` (overridable per dimension under `[worlds.<id>]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorldDefaultsConfig {
    pub view_distance: i32,
    pub simulation_distance: i32,
    pub generator: GeneratorKind,
    /// Optional world seed; when unset (`None`), a random seed is auto-generated for new worlds
    /// and persisted in `level.dat`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    pub chunk_unload_delay_secs: u64,
    pub elytra_movement_check: bool,
    pub player_movement_check: bool,
    pub prevent_moving_into_unloaded_chunks: bool,
    pub anti_xray: AntiXrayConfig,
    pub entity_activation_range: EntityActivationConfig,
    /// Paper `entities.behavior.spawner-nerfed-mobs-should-jump` (default `false`).
    pub spawner_nerfed_mobs_should_jump: bool,
    /// Paper `entities.spawning.all-chunks-are-slime-chunks` (default `false`).
    pub slime_all_chunks_are_slime_chunks: bool,
    /// Spigot `world-settings.seed-slime` (default `987234911`).
    pub slime_seed: i64,
    /// Paper `entities.spawning.slime-spawn-height.surface-biome.minimum`.
    pub slime_surface_spawn_min_y: i32,
    /// Paper `entities.spawning.slime-spawn-height.surface-biome.maximum`.
    pub slime_surface_spawn_max_y: i32,
    /// Paper `entities.spawning.slime-spawn-height.slime-chunk.maximum`.
    pub slime_chunk_spawn_max_y: i32,
    /// Paper `entities.behavior.phantoms-only-attack-insomniacs` (default `true`).
    pub phantoms_only_attack_insomniacs: bool,
    /// Paper `entities.behavior.player-insomnia-start-ticks` (default `72000`).
    pub player_insomnia_start_ticks: i32,
    /// Paper `entities.behavior.phantoms-do-not-spawn-on-creative-players` (default `true`).
    pub phantoms_do_not_spawn_on_creative_players: bool,
    /// Paper `entities.behavior.piglins-guard-chests` (default `true`).
    pub piglins_guard_chests: bool,
    pub zombies_target_turtle_eggs: bool,
    pub zombie_door_breaking_difficulties: Vec<u8>,
    /// Paper `entities.mob-effects.spiders-immune-to-poison-effect` (default `true`).
    pub spiders_immune_to_poison_effect: bool,
    /// Paper `entities.mob-effects.immune-to-wither-effect.wither-skeleton` (default `true`).
    pub wither_skeleton_immune_to_wither_effect: bool,
    /// Paper `entities.behavior.inactive-mob-goal-selector-throttle-rate` (default `None` / disabled).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inactive_mob_goal_selector_throttle_rate: Option<u32>,
    pub max_path_searches_per_tick: usize,
    pub max_stroll_starts_per_tick: usize,
}

// Paper WorldConfiguration.chunks.delayChunkUnloadsBy.
pub(crate) const DEFAULT_CHUNK_UNLOAD_DELAY_SECS: u64 = 10;

impl Default for WorldDefaultsConfig {
    fn default() -> Self {
        Self {
            view_distance: 6,
            simulation_distance: 6,
            generator: GeneratorKind::Noise,
            seed: None,
            chunk_unload_delay_secs: DEFAULT_CHUNK_UNLOAD_DELAY_SECS,
            elytra_movement_check: true,
            player_movement_check: true,
            prevent_moving_into_unloaded_chunks: false,
            anti_xray: AntiXrayConfig::default(),
            entity_activation_range: EntityActivationConfig::default(),
            spawner_nerfed_mobs_should_jump: false,
            slime_all_chunks_are_slime_chunks: false,
            slime_seed: 987_234_911,
            slime_surface_spawn_min_y: 50,
            slime_surface_spawn_max_y: 70,
            slime_chunk_spawn_max_y: 40,
            phantoms_only_attack_insomniacs: true,
            player_insomnia_start_ticks: 72_000,
            phantoms_do_not_spawn_on_creative_players: true,
            piglins_guard_chests: true,
            zombies_target_turtle_eggs: true,
            zombie_door_breaking_difficulties: vec![3],
            spiders_immune_to_poison_effect: true,
            wither_skeleton_immune_to_wither_effect: true,
            inactive_mob_goal_selector_throttle_rate: None,
            max_path_searches_per_tick: AiBudget::default().max_path_searches,
            max_stroll_starts_per_tick: AiBudget::default().max_stroll_starts,
        }
    }
}

/// Sparse per-dimension override under `[worlds."minecraft:the_nether"]`, etc.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorldOverrideConfig {
    pub view_distance: Option<i32>,
    pub simulation_distance: Option<i32>,
    pub generator: Option<GeneratorKind>,
    pub seed: Option<i64>,
    pub chunk_unload_delay_secs: Option<u64>,
    pub elytra_movement_check: Option<bool>,
    pub player_movement_check: Option<bool>,
    pub prevent_moving_into_unloaded_chunks: Option<bool>,
    pub anti_xray: Option<AntiXrayConfig>,
    pub entity_activation_range: Option<EntityActivationConfig>,
    pub spawner_nerfed_mobs_should_jump: Option<bool>,
    pub slime_all_chunks_are_slime_chunks: Option<bool>,
    pub slime_seed: Option<i64>,
    pub slime_surface_spawn_min_y: Option<i32>,
    pub slime_surface_spawn_max_y: Option<i32>,
    pub slime_chunk_spawn_max_y: Option<i32>,
    pub phantoms_only_attack_insomniacs: Option<bool>,
    pub player_insomnia_start_ticks: Option<i32>,
    pub phantoms_do_not_spawn_on_creative_players: Option<bool>,
    pub piglins_guard_chests: Option<bool>,
    pub zombies_target_turtle_eggs: Option<bool>,
    pub zombie_door_breaking_difficulties: Option<Vec<u8>>,
    pub spiders_immune_to_poison_effect: Option<bool>,
    pub wither_skeleton_immune_to_wither_effect: Option<bool>,
    pub inactive_mob_goal_selector_throttle_rate: Option<u32>,
    pub max_path_searches_per_tick: Option<usize>,
    pub max_stroll_starts_per_tick: Option<usize>,
}

impl WorldDefaultsConfig {
    pub fn ai_budget(&self) -> AiBudget {
        AiBudget {
            max_path_searches: self.max_path_searches_per_tick,
            max_stroll_starts: self.max_stroll_starts_per_tick,
        }
    }

    /// Merges a sparse per-dimension override on top of these defaults.
    pub fn apply_override(&self, ov: &WorldOverrideConfig) -> Self {
        Self {
            view_distance: ov.view_distance.unwrap_or(self.view_distance),
            simulation_distance: ov.simulation_distance.unwrap_or(self.simulation_distance),
            generator: ov.generator.unwrap_or(self.generator),
            seed: ov.seed.or(self.seed),
            elytra_movement_check: ov
                .elytra_movement_check
                .unwrap_or(self.elytra_movement_check),
            player_movement_check: ov
                .player_movement_check
                .unwrap_or(self.player_movement_check),
            prevent_moving_into_unloaded_chunks: ov
                .prevent_moving_into_unloaded_chunks
                .unwrap_or(self.prevent_moving_into_unloaded_chunks),
            chunk_unload_delay_secs: ov
                .chunk_unload_delay_secs
                .unwrap_or(self.chunk_unload_delay_secs),
            anti_xray: ov
                .anti_xray
                .clone()
                .unwrap_or_else(|| self.anti_xray.clone()),
            zombies_target_turtle_eggs: ov
                .zombies_target_turtle_eggs
                .unwrap_or(self.zombies_target_turtle_eggs),
            zombie_door_breaking_difficulties: ov
                .zombie_door_breaking_difficulties
                .clone()
                .unwrap_or_else(|| self.zombie_door_breaking_difficulties.clone()),
            spiders_immune_to_poison_effect: ov
                .spiders_immune_to_poison_effect
                .unwrap_or(self.spiders_immune_to_poison_effect),
            wither_skeleton_immune_to_wither_effect: ov
                .wither_skeleton_immune_to_wither_effect
                .unwrap_or(self.wither_skeleton_immune_to_wither_effect),
            spawner_nerfed_mobs_should_jump: ov
                .spawner_nerfed_mobs_should_jump
                .unwrap_or(self.spawner_nerfed_mobs_should_jump),
            slime_all_chunks_are_slime_chunks: ov
                .slime_all_chunks_are_slime_chunks
                .unwrap_or(self.slime_all_chunks_are_slime_chunks),
            slime_seed: ov.slime_seed.unwrap_or(self.slime_seed),
            slime_surface_spawn_min_y: ov
                .slime_surface_spawn_min_y
                .unwrap_or(self.slime_surface_spawn_min_y),
            slime_surface_spawn_max_y: ov
                .slime_surface_spawn_max_y
                .unwrap_or(self.slime_surface_spawn_max_y),
            slime_chunk_spawn_max_y: ov
                .slime_chunk_spawn_max_y
                .unwrap_or(self.slime_chunk_spawn_max_y),
            phantoms_only_attack_insomniacs: ov
                .phantoms_only_attack_insomniacs
                .unwrap_or(self.phantoms_only_attack_insomniacs),
            player_insomnia_start_ticks: ov
                .player_insomnia_start_ticks
                .unwrap_or(self.player_insomnia_start_ticks),
            phantoms_do_not_spawn_on_creative_players: ov
                .phantoms_do_not_spawn_on_creative_players
                .unwrap_or(self.phantoms_do_not_spawn_on_creative_players),
            piglins_guard_chests: ov.piglins_guard_chests.unwrap_or(self.piglins_guard_chests),
            inactive_mob_goal_selector_throttle_rate: ov
                .inactive_mob_goal_selector_throttle_rate
                .or(self.inactive_mob_goal_selector_throttle_rate),
            max_path_searches_per_tick: ov
                .max_path_searches_per_tick
                .unwrap_or(self.max_path_searches_per_tick),
            max_stroll_starts_per_tick: ov
                .max_stroll_starts_per_tick
                .unwrap_or(self.max_stroll_starts_per_tick),
            entity_activation_range: ov
                .entity_activation_range
                .unwrap_or(self.entity_activation_range),
        }
    }
}

/// Top-level `zcraft.toml` document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZCraftConfig {
    pub server: GlobalServerConfig,
    pub world_defaults: WorldDefaultsConfig,
    #[serde(default)]
    pub worlds: BTreeMap<String, WorldOverrideConfig>,
}

/// Minimal default `zcraft.toml` written on first launch; omitted keys use built-in defaults.
pub const MINIMAL_DEFAULT_TOML: &str = r#"# ZCraft minimal configuration. Omitted keys use built-in defaults.

[server]
bind_addr = "0.0.0.0:25565"
motd = "ZCraft Rust Server (MC 26.3)"
max_players = 100
online_mode = true
world_dir = "world"
auto_download_vanilla_data = true

[world_defaults]
view_distance = 6
simulation_distance = 6
generator = "noise"
"#;

impl ZCraftConfig {
    pub fn from_toml_str(input: &str) -> Result<Self, ConfigError> {
        Ok(toml::from_str(input)?)
    }

    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Loads `zcraft.toml` from `path`, or writes a minimal default config file if it does not exist.
    pub fn load_or_create(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        if path.exists() {
            let content = fs::read_to_string(path)?;
            Self::from_toml_str(&content)
        } else {
            let cfg = Self::default();
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, MINIMAL_DEFAULT_TOML)?;
            Ok(cfg)
        }
    }

    /// Resolves the effective world configuration for `dimension` (e.g. `"minecraft:overworld"`).
    pub fn resolve_world(&self, dimension: &str) -> WorldDefaultsConfig {
        match self.worlds.get(dimension) {
            Some(ov) => self.world_defaults.apply_override(ov),
            None => self.world_defaults.clone(),
        }
    }

    /// Converts this layered TOML configuration into the runtime `ServerConfig`.
    pub fn to_server_config(&self) -> ServerConfig {
        let overworld = self.resolve_world("minecraft:overworld");
        ServerConfig {
            bind_addr: self.server.bind_addr,
            motd: self.server.motd.clone(),
            max_players: self.server.max_players,
            view_distance: overworld.view_distance,
            simulation_distance: overworld.simulation_distance,
            compression_threshold: self.server.compression_threshold,
            online_mode: self.server.online_mode,
            default_game_mode: self.server.default_game_mode,
            session_server_url: self.server.session_server_url.clone(),
            region_dir: None,
            world_dir: self.server.world_dir.clone(),
            datapack_dir: self.server.datapack_dir.clone(),
            vanilla_cache_dir: self.server.vanilla_cache_dir.clone(),
            auto_download_vanilla_data: self.server.auto_download_vanilla_data,
            generator: overworld.generator,
            seed: overworld.seed,
            enforce_op: self.server.enforce_op,
            ops: self.server.ops.clone(),
            pause_when_empty_seconds: self.server.pause_when_empty_seconds,
            world_defaults: self.world_defaults.clone(),
            world_overrides: self.worlds.clone(),
        }
    }
}

/// Runtime server configuration passed to `ZCraftServer::bind`.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub motd: String,
    pub max_players: u32,
    pub view_distance: i32,
    pub simulation_distance: i32,
    pub compression_threshold: Option<usize>,
    pub online_mode: bool,
    pub default_game_mode: crate::entity::GameMode,
    pub session_server_url: String,
    /// Optional explicit Anvil `region/` directory. Takes precedence over `world_dir/region`.
    pub region_dir: Option<PathBuf>,
    /// Optional root world directory containing `level.dat` and `region/`.
    pub world_dir: Option<PathBuf>,
    /// Optional explicit Minecraft datapack `data/` directory for loading `.nbt` structure templates.
    pub datapack_dir: Option<PathBuf>,
    /// Cache directory for runtime-downloaded official Mojang `server.jar` and extracted `data/`.
    pub vanilla_cache_dir: PathBuf,
    /// Whether to download & extract official Mojang `server.jar` data automatically at startup.
    pub auto_download_vanilla_data: bool,
    pub generator: GeneratorKind,
    /// Optional world seed; when `None`, a random seed is auto-generated for new worlds.
    pub seed: Option<i64>,
    pub enforce_op: bool,
    pub ops: Vec<String>,
    /// Seconds with zero online players before the server autosaves and pauses world ticking (`0` disables).
    pub pause_when_empty_seconds: u64,
    pub world_defaults: WorldDefaultsConfig,
    pub world_overrides: BTreeMap<String, WorldOverrideConfig>,
}

impl ServerConfig {
    /// Returns the effective `region/` directory path if disk persistence is enabled.
    pub fn effective_region_dir(&self) -> Option<PathBuf> {
        self.region_dir
            .clone()
            .or_else(|| self.world_dir.as_ref().map(|w| w.join("region")))
    }

    /// Returns the `level.dat` path when `world_dir` is configured.
    pub fn level_dat_path(&self) -> Option<PathBuf> {
        self.world_dir.as_ref().map(|w| w.join("level.dat"))
    }

    /// Resolves effective per-dimension settings by merging `world_overrides` over `world_defaults`.
    pub fn resolve_world(&self, dimension: &str) -> WorldDefaultsConfig {
        match self.world_overrides.get(dimension) {
            Some(ov) => self.world_defaults.apply_override(ov),
            None => self.world_defaults.clone(),
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: "0.0.0.0:25565".parse().unwrap(),
            motd: "ZCraft Rust Server (MC 26.3)".to_owned(),
            max_players: 100,
            view_distance: 4,
            simulation_distance: 4,
            compression_threshold: Some(256),
            online_mode: true,
            default_game_mode: crate::entity::GameMode::Creative,
            session_server_url: DEFAULT_SESSION_SERVER_URL.to_owned(),
            region_dir: None,
            world_dir: None,
            datapack_dir: None,
            vanilla_cache_dir: PathBuf::from(".zcraft/vanilla"),
            auto_download_vanilla_data: false,
            generator: GeneratorKind::Superflat,
            seed: None,
            enforce_op: false,
            ops: Vec::new(),
            pause_when_empty_seconds: 60,
            world_defaults: WorldDefaultsConfig::default(),
            world_overrides: BTreeMap::new(),
        }
    }
}

impl From<&ZCraftConfig> for ServerConfig {
    fn from(cfg: &ZCraftConfig) -> Self {
        cfg.to_server_config()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn toml_layered_config_parses_and_merges_per_world_overrides() {
        let raw = r#"
[server]
bind_addr = "0.0.0.0:25570"
motd = "Layered ZCraft"
online_mode = false
enforce_op = true
ops = ["Alice"]

[world_defaults]
view_distance = 8
simulation_distance = 6
generator = "noise"
seed = 123456789
player_movement_check = false
prevent_moving_into_unloaded_chunks = true
spawner_nerfed_mobs_should_jump = true
spiders_immune_to_poison_effect = false
wither_skeleton_immune_to_wither_effect = false
inactive_mob_goal_selector_throttle_rate = 4
max_path_searches_per_tick = 7
max_stroll_starts_per_tick = 80

[world_defaults.entity_activation_range]
raiders = 48
water = 12
ignore_spectators = true
tick_inactive_villagers = false

[world_defaults.anti_xray]
enabled = true
mode = "obfuscate"
max_y = 48

[worlds."minecraft:the_nether"]
view_distance = 5
player_movement_check = true
elytra_movement_check = false
prevent_moving_into_unloaded_chunks = false
spawner_nerfed_mobs_should_jump = false
spiders_immune_to_poison_effect = true
wither_skeleton_immune_to_wither_effect = true
inactive_mob_goal_selector_throttle_rate = 2
max_stroll_starts_per_tick = 0
generator = "void"

[worlds."minecraft:the_nether".anti_xray]
enabled = false
mode = "off"
max_y = 32
"#;
        let cfg = ZCraftConfig::from_toml_str(raw).unwrap();
        assert_eq!(cfg.server.bind_addr.port(), 25570);
        assert!(!cfg.server.online_mode);
        assert!(cfg.server.enforce_op);
        assert_eq!(cfg.server.ops, vec!["Alice"]);

        let overworld = cfg.resolve_world("minecraft:overworld");
        assert_eq!(overworld.view_distance, 8);
        assert_eq!(overworld.generator, GeneratorKind::Noise);
        assert_eq!(overworld.seed, Some(123456789));
        assert!(overworld.anti_xray.enabled);
        assert_eq!(overworld.anti_xray.mode, AntiXrayMode::Obfuscate);

        let nether = cfg.resolve_world("minecraft:the_nether");
        assert_eq!(nether.view_distance, 5);
        assert!(!overworld.player_movement_check && overworld.elytra_movement_check);
        assert!(nether.player_movement_check && !nether.elytra_movement_check);
        assert!(WorldDefaultsConfig::default().player_movement_check);
        assert!(overworld.prevent_moving_into_unloaded_chunks);
        assert!(!nether.prevent_moving_into_unloaded_chunks);
        assert!(!WorldDefaultsConfig::default().prevent_moving_into_unloaded_chunks);
        assert!(overworld.spawner_nerfed_mobs_should_jump);
        assert!(!nether.spawner_nerfed_mobs_should_jump);
        assert!(!WorldDefaultsConfig::default().spawner_nerfed_mobs_should_jump);
        assert!(!overworld.spiders_immune_to_poison_effect);
        assert!(nether.spiders_immune_to_poison_effect);
        assert!(WorldDefaultsConfig::default().spiders_immune_to_poison_effect);
        assert!(!overworld.wither_skeleton_immune_to_wither_effect);
        assert!(nether.wither_skeleton_immune_to_wither_effect);
        assert!(WorldDefaultsConfig::default().wither_skeleton_immune_to_wither_effect);
        assert_eq!(overworld.inactive_mob_goal_selector_throttle_rate, Some(4));
        assert_eq!(nether.inactive_mob_goal_selector_throttle_rate, Some(2));
        assert_eq!(
            WorldDefaultsConfig::default().inactive_mob_goal_selector_throttle_rate,
            None
        );
        assert_eq!(overworld.entity_activation_range.raiders, 48);
        assert_eq!(overworld.entity_activation_range.water, 12);
        assert!(overworld.entity_activation_range.ignore_spectators);
        assert!(!overworld.entity_activation_range.tick_inactive_villagers);
        let default_ear = EntityActivationConfig::default();
        assert_eq!(default_ear.monsters, 32);
        assert_eq!(default_ear.animals, 32);
        assert_eq!(default_ear.raiders, 64);
        assert_eq!(default_ear.villagers, 32);
        assert_eq!(default_ear.water, 16);
        assert_eq!(default_ear.flying_monsters, 32);
        assert_eq!(default_ear.misc, 16);
        assert_eq!(default_ear.items, 16);
        assert!(!default_ear.ignore_spectators);
        assert!(default_ear.tick_inactive_villagers);
        assert_eq!(
            overworld.ai_budget(),
            AiBudget {
                max_path_searches: 7,
                max_stroll_starts: 80
            }
        );
        assert_eq!(
            nether.ai_budget(),
            AiBudget {
                max_path_searches: 7,
                max_stroll_starts: 0
            }
        );
        assert_eq!(nether.simulation_distance, 6); // inherited from defaults
        assert_eq!(nether.generator, GeneratorKind::Void);
        assert_eq!(nether.seed, Some(123456789)); // inherited from defaults
        assert!(!nether.anti_xray.enabled);

        let runtime = cfg.to_server_config();
        assert_eq!(runtime.view_distance, 8);
        assert_eq!(runtime.seed, Some(123456789));
        assert_eq!(runtime.generator, GeneratorKind::Noise);
    }

    #[test]
    fn load_or_create_writes_default_and_reloads_identically() {
        let path = std::env::temp_dir()
            .join(format!("zcraft_cfg_{}", Uuid::new_v4().simple()))
            .join("zcraft.toml");
        let created = ZCraftConfig::load_or_create(&path).unwrap();
        assert!(path.exists());
        assert_eq!(created.world_defaults.seed, None);
        assert_eq!(created.world_defaults.ai_budget(), AiBudget::default());
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(written, MINIMAL_DEFAULT_TOML);
        assert!(!written.contains("compression_threshold"));
        assert!(!written.contains("anti_xray"));
        assert!(!written.contains("[worlds"));
        let reloaded = ZCraftConfig::load_or_create(&path).unwrap();
        assert_eq!(created, reloaded);
        assert_eq!(reloaded, ZCraftConfig::default());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
