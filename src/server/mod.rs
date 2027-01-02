//! Async Minecraft server runtime (`net.minecraft.server`).

pub mod auth;
pub mod command;
pub mod config;
pub mod connection;
pub mod eula;
pub mod level;
pub mod tick;
pub mod vanilla_assets;

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicI32;

use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::core::{
    BlockPos, ChunkPos, MC_VERSION, PROTOCOL_VERSION, RuntimeSynchronizedData, TICKS_PER_SECOND,
    Vec3, WORLD_VERSION,
};
use crate::world::{
    AntiXrayEngine, BiomeSpawnTable, BlockLightTable, ChunkGenerator, ChunkManager, DIM_OVERWORLD,
    DIM_THE_END, DIM_THE_NETHER, DimensionNoiseSettings, DimensionTypeRegistry, EndChunkGenerator,
    GameplayDataPack, LevelData, NetherChunkGenerator, NoiseChunkGenerator, OverworldDataPack,
    StructureRegistry, SuperflatGenerator, VoidGenerator, dimension_region_dir,
};

pub use auth::{DEFAULT_SESSION_SERVER_URL, MojangAuthClient, VerifiedProfile};
pub use command::{CommandTree, execute_command, permission};
pub use config::{
    AiBudget, AntiXrayConfig, AntiXrayMode, ConfigError, EntityActivationConfig, GeneratorKind,
    GlobalServerConfig, MINIMAL_DEFAULT_TOML, ServerConfig, WorldDefaultsConfig,
    WorldOverrideConfig, ZCraftConfig,
};
pub use connection::SharedServerState;
pub use eula::{EULA_FILE_NAME, EULA_URL, EulaError, check_eula};
pub use level::{
    AiWork, CoordinatorEvent, CrossDimensionTransfer, DEFAULT_OUTBOUND_MAX_BYTES,
    DEFAULT_OUTBOUND_MAX_PACKETS, DEFAULT_REGION_MERGE_DISTANCE, DimensionActor, DimensionHandle,
    DimensionMessage, DimensionRuntime, DimensionSummary, DimensionWorld, END_SPAWN_POS,
    LevelAction, LevelHandle, LevelRouter, NETHER_SPAWN_POS, OutboundPacket, OutboundReceiver,
    OutboundSendError, OutboundSender, PacketBroadcaster, RegionEntitySnapshot, RegionPartitioner,
    RegionScheduler, RegionTickDelta, RegionWorkItem, SPAWN_POS, ServerCoordinator, ServerLevel,
    SpatialEntityTracker, TickRegion, TrackedEntity, TrackerSyncDiff, outbound_channel,
    outbound_channel_with_limits, wrap_in_bundles,
};
pub use tick::{
    DEFAULT_CATCHUP_TICKS, DEFAULT_TICK_DURATION, LevelPerfStats, MAX_TICK_RATE, MIN_TICK_RATE,
    PerfSnapshot, TickMetrics, TickRateManager, TickScheduler, TickStep,
};
pub use vanilla_assets::{
    VanillaAssetsError, download_official_server_jar, ensure_embedded_worldgen_dir,
    ensure_vanilla_data, extract_data_from_server_jar,
};

/// Top-level async ZCraft server instance backed by independent 20 TPS `DimensionActor`s.
pub struct ZCraftServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    shared: Arc<SharedServerState>,
    overworld_actor: DimensionActor,
    overworld_handle: DimensionHandle,
    secondary_actors: Vec<(DimensionActor, DimensionHandle)>,
    coordinator: ServerCoordinator,
    metrics: Arc<TickMetrics>,
    internal_shutdown_rx: watch::Receiver<bool>,
}

fn slime_spawn_config(c: &WorldDefaultsConfig) -> crate::server::level::SlimeSpawnConfig {
    crate::server::level::SlimeSpawnConfig {
        all_chunks_are_slime_chunks: c.slime_all_chunks_are_slime_chunks,
        seed: c.slime_seed,
        surface_min_y: c.slime_surface_spawn_min_y,
        surface_max_y: c.slime_surface_spawn_max_y,
        chunk_max_y: c.slime_chunk_spawn_max_y,
    }
}

impl ZCraftServer {
    pub async fn bind(config: ServerConfig) -> io::Result<Self> {
        let metrics = Arc::new(TickMetrics::default());
        let (internal_shutdown_tx, internal_shutdown_rx) = watch::channel(false);

        // Resolve runtime vanilla datapack directory (explicit `datapack_dir`, or auto-downloaded official Mojang jar)
        let vanilla_data_dir = if let Some(dir) = &config.datapack_dir {
            Some(dir.clone())
        } else if config.auto_download_vanilla_data {
            match ensure_vanilla_data(&config.vanilla_cache_dir, MC_VERSION, true).await {
                Ok(dir) => Some(dir),
                Err(e) => {
                    warn!(error = %e, "failed to prepare official vanilla data; falling back to defaults");
                    None
                }
            }
        } else {
            None
        };

        let synchronized_data = Arc::new(match &vanilla_data_dir {
            Some(dir) => RuntimeSynchronizedData::load_from_datapack(dir),
            None => RuntimeSynchronizedData::from_embedded(),
        });

        let overworld_pack = match &vanilla_data_dir {
            Some(dir) => OverworldDataPack::load_from_datapack(dir),
            None => OverworldDataPack::embedded(),
        };
        let dim_types = match &vanilla_data_dir {
            Some(dir) => DimensionTypeRegistry::load_from_datapack(dir),
            None => DimensionTypeRegistry::embedded(),
        };
        let sea_level = overworld_pack.sea_level;

        let mut embedded_worldgen_fallback = false;
        let local_datapack_dir = vanilla_data_dir
            .clone()
            .or_else(|| {
                let bundled = Path::new("assets/vanilla/26.3/data");
                bundled.is_dir().then(|| PathBuf::from(bundled))
            })
            .or_else(|| match ensure_embedded_worldgen_dir() {
                Ok(dir) => {
                    embedded_worldgen_fallback = true;
                    Some(dir)
                }
                Err(e) => {
                    warn!(error = %e, "failed to extract embedded vanilla worldgen bundle");
                    None
                }
            });

        let level_dat_path_cfg = config.level_dat_path();
        let level_dat_existed = level_dat_path_cfg.as_ref().is_some_and(|p| p.exists());
        let existing_level_data = if level_dat_existed {
            level_dat_path_cfg
                .as_deref()
                .and_then(|p| LevelData::load(p).ok())
        } else {
            None
        };
        let effective_seed: i64 = if let Some(ref existing) = existing_level_data {
            existing.seed
        } else if let Some(configured_seed) = config.seed {
            configured_seed
        } else {
            let (hi, lo) = uuid::Uuid::new_v4().as_u64_pair();
            let generated = (hi ^ lo.rotate_left(17)) as i64;
            info!(seed = generated, "auto-generated random world seed");
            generated
        };

        let overworld_dim_type = dim_types.overworld();
        let nether_dim_type = dim_types.nether();
        let end_dim_type = dim_types.the_end();

        let (generator, ((nether_gen, nether_settings), ((end_gen, end_settings), gameplay))) =
            rayon::join(
                || -> Arc<dyn ChunkGenerator> {
                    match config.generator {
                        GeneratorKind::Void => Arc::new(VoidGenerator),
                        GeneratorKind::Superflat => Arc::new(SuperflatGenerator::default()),
                        GeneratorKind::Noise => {
                            let structures = match &local_datapack_dir {
                                Some(dir) if !embedded_worldgen_fallback => {
                                    let reg = StructureRegistry::load_from_vanilla_datapack(dir);
                                    info!(
                                        datapack = %dir.display(),
                                        structure_rules = reg.rules().len(),
                                        templates = reg.template_count(),
                                        loot_tables = reg.loot_tables().len(),
                                        ores = overworld_pack.ores.len(),
                                        trees = overworld_pack.trees.len(),
                                        "loaded data-driven vanilla worldgen, structures, and loot tables"
                                    );
                                    Arc::new(reg)
                                }
                                _ => Arc::new(StructureRegistry::embedded()),
                            };
                            let mut noise_gen = NoiseChunkGenerator::from_datapack(
                                effective_seed,
                                overworld_pack,
                                structures,
                            );
                            if let Some(dir) = &local_datapack_dir {
                                noise_gen = noise_gen.with_vanilla_density_pipeline(dir);
                            }
                            Arc::new(noise_gen)
                        }
                    }
                },
                || {
                    rayon::join(
                        || -> (Arc<dyn ChunkGenerator>, DimensionNoiseSettings) {
                            let nether_settings = match &vanilla_data_dir {
                                Some(d) => DimensionNoiseSettings::load_from_datapack(d, "nether")
                                    .unwrap_or_else(DimensionNoiseSettings::nether_default),
                                None => DimensionNoiseSettings::embedded("nether")
                                    .unwrap_or_else(DimensionNoiseSettings::nether_default),
                            };
                            let mut nether_noise = NetherChunkGenerator::new(
                                effective_seed,
                                &nether_dim_type,
                                &nether_settings,
                            );
                            if let Some(dir) = &local_datapack_dir {
                                nether_noise = nether_noise.with_vanilla_density_pipeline(dir);
                            }
                            (Arc::new(nether_noise), nether_settings)
                        },
                        || {
                            rayon::join(
                                || -> (Arc<dyn ChunkGenerator>, DimensionNoiseSettings) {
                                    let end_settings = match &vanilla_data_dir {
                                        Some(d) => {
                                            DimensionNoiseSettings::load_from_datapack(d, "end")
                                                .unwrap_or_else(DimensionNoiseSettings::end_default)
                                        }
                                        None => DimensionNoiseSettings::embedded("end")
                                            .unwrap_or_else(DimensionNoiseSettings::end_default),
                                    };
                                    let mut end_noise = EndChunkGenerator::new(
                                        effective_seed,
                                        &end_dim_type,
                                        &end_settings,
                                    );
                                    if let Some(dir) = &local_datapack_dir {
                                        end_noise = end_noise.with_vanilla_density_pipeline(dir);
                                    }
                                    (Arc::new(end_noise), end_settings)
                                },
                                || {
                                    Arc::new(match &vanilla_data_dir {
                                        Some(dir) => GameplayDataPack::load_from_datapack(dir),
                                        None => GameplayDataPack::embedded(),
                                    })
                                },
                            )
                        },
                    )
                },
            );
        if matches!(config.generator, GeneratorKind::Noise) {
            let warm_gen = Arc::clone(&generator);
            tokio::task::spawn_blocking(move || {
                let _ = warm_gen.nearest_stronghold(BlockPos::ZERO);
            });
        }
        let chunks = match config.effective_region_dir() {
            Some(dir) => ChunkManager::with_region_dir_layout(
                dir,
                generator,
                overworld_dim_type.section_count(),
                overworld_dim_type.has_skylight,
            )
            .map_err(|e| io::Error::other(format!("failed to open region dir: {e}")))?,
            None => ChunkManager::in_memory(generator),
        };
        let chunks = Arc::new(apply_anti_xray(chunks, &config, DIM_OVERWORLD));

        // Initialize Nether (`DIM-1/region`) and The End (`DIM1/region`) chunk managers
        let nether_chunks = match &config.world_dir {
            Some(world_dir) => ChunkManager::with_region_dir_layout(
                dimension_region_dir(world_dir, DIM_THE_NETHER),
                nether_gen,
                nether_dim_type.section_count(),
                nether_dim_type.has_skylight,
            )
            .map_err(|e| io::Error::other(format!("failed to open Nether region dir: {e}")))?,
            None => ChunkManager::in_memory(nether_gen),
        };
        let nether_chunks = Arc::new(apply_anti_xray(nether_chunks, &config, DIM_THE_NETHER));

        let end_chunks = match &config.world_dir {
            Some(world_dir) => ChunkManager::with_region_dir_layout(
                dimension_region_dir(world_dir, DIM_THE_END),
                end_gen,
                end_dim_type.section_count(),
                end_dim_type.has_skylight,
            )
            .map_err(|e| io::Error::other(format!("failed to open End region dir: {e}")))?,
            None => ChunkManager::in_memory(end_gen),
        };
        let end_chunks = Arc::new(apply_anti_xray(end_chunks, &config, DIM_THE_END));

        let next_entity_id = Arc::new(AtomicI32::new(1));
        info!(
            recipes = gameplay.recipes.total_count(),
            loot_tables = gameplay.loot_tables.len(),
            damage_types = gameplay.damage_types.len(),
            block_tags = gameplay.tags.block_tag_count(),
            item_tags = gameplay.tags.item_tag_count(),
            source = if vanilla_data_dir.is_some() {
                "datapack"
            } else {
                "embedded"
            },
            "loaded data-driven vanilla gameplay tables"
        );
        let spawn_table = local_datapack_dir
            .as_ref()
            .map(|p| BiomeSpawnTable::load_from_datapack(p.as_path()))
            .filter(|t| !t.by_biome.is_empty())
            .map(Arc::new);

        let is_flat = matches!(config.generator, GeneratorKind::Superflat);
        let is_void = matches!(config.generator, GeneratorKind::Void);
        let (mut loaded_level_data, level_dat_path) =
            if let Some(level_dat_path) = level_dat_path_cfg {
                let level_name = config
                    .world_dir
                    .as_ref()
                    .and_then(|d| d.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("world")
                    .to_owned();
                let mut defaults = LevelData {
                    level_name,
                    seed: effective_seed,
                    game_type: config.default_game_mode as u8,
                    ..Default::default()
                };
                if !level_dat_existed && !is_void {
                    defaults.spawn_pos = find_vanilla_world_spawn(
                        &chunks,
                        overworld_dim_type.min_y,
                        overworld_dim_type.height,
                    )
                    .await;
                }
                let loaded = LevelData::load_or_create(&level_dat_path, defaults)
                    .map_err(|e| io::Error::other(format!("failed to load level.dat: {e}")))?;
                (loaded, Some(level_dat_path))
            } else {
                let mut defaults = LevelData {
                    seed: effective_seed,
                    game_type: config.default_game_mode as u8,
                    ..Default::default()
                };
                if !is_void {
                    defaults.spawn_pos = find_vanilla_world_spawn(
                        &chunks,
                        overworld_dim_type.min_y,
                        overworld_dim_type.height,
                    )
                    .await;
                }
                (defaults, None)
            };

        // Migrate legacy worlds whose saved spawn was the hardcoded superflat default `(0, -48, 0)`
        // buried inside solid rock in a 3D noise world.
        if level_dat_existed
            && !is_flat
            && !is_void
            && loaded_level_data.spawn_pos == BlockPos::new(0, -48, 0)
            && is_spawn_obstructed(&chunks, loaded_level_data.spawn_pos).await
        {
            let new_spawn = find_vanilla_world_spawn(
                &chunks,
                overworld_dim_type.min_y,
                overworld_dim_type.height,
            )
            .await;
            info!(
                old = ?loaded_level_data.spawn_pos,
                new = ?new_spawn,
                "relocated obstructed legacy spawn point to safe surface"
            );
            loaded_level_data.spawn_pos = new_spawn;
            if let Some(path) = &level_dat_path {
                let _ = loaded_level_data.save(path);
            }
        }

        let overworld_spawn = Vec3::new(
            f64::from(loaded_level_data.spawn_pos.x) + 0.5,
            f64::from(loaded_level_data.spawn_pos.y),
            f64::from(loaded_level_data.spawn_pos.z) + 0.5,
        );
        let player_data_dir = config.world_dir.as_ref().map(|d| d.join("playerdata"));
        let ops_path = config.world_dir.as_ref().map(|d| d.join("ops.json"));
        let persisted_ops = ops_path
            .as_deref()
            .map(level::load_ops_file)
            .unwrap_or_default();

        let dragon_killed = Arc::new(std::sync::atomic::AtomicBool::new(
            loaded_level_data.dragon_killed,
        ));
        let configure_actor =
            |actor: &mut DimensionActor, world: &WorldDefaultsConfig, save_level_dat: bool| {
                let lvl = actor.level_mut();
                lvl.ai_budget = world.ai_budget();
                lvl.set_gameplay_data(Arc::clone(&gameplay));
                if let Some(table) = &spawn_table {
                    lvl.set_spawn_table(Arc::clone(table));
                }
                lvl.enforce_op = config.enforce_op;
                lvl.default_game_mode = config.default_game_mode;
                lvl.dragon_killed = Arc::clone(&dragon_killed);
                lvl.pause_when_empty_seconds = config.pause_when_empty_seconds;
                for op in &config.ops {
                    lvl.add_op(op.clone());
                }
                for op in &persisted_ops {
                    lvl.add_op(op.clone());
                }
                lvl.set_player_data_dir(player_data_dir.clone());
                if save_level_dat {
                    lvl.set_ops_path(ops_path.clone());
                }
                lvl.apply_level_data(
                    loaded_level_data.clone(),
                    if save_level_dat {
                        level_dat_path.clone()
                    } else {
                        None
                    },
                );
            };

        // Preload the Overworld spawn area before returning from `bind` so the first player login
        // hits warm chunks + terrain cache, and so login never races an in-flight background preload.
        {
            let spawn_chunk = overworld_spawn.block_pos().chunk_pos();
            let preload_r = level::INITIAL_LOGIN_CHUNK_RADIUS + 1;
            let (spawn_ring, _) = crate::world::chunk_view_diff(None, spawn_chunk, preload_r);
            let started = std::time::Instant::now();
            let newly_loaded = chunks.ensure_tickets_loaded(&spawn_ring).await;
            info!(
                requested = spawn_ring.len(),
                newly_loaded,
                loaded_total = chunks.loaded_chunk_count_sync(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "preloaded spawn chunks before accepting players"
            );
        }

        let overworld_config = config.resolve_world(DIM_OVERWORLD);
        let overworld_world = DimensionWorld {
            id: DIM_OVERWORLD.to_owned(),
            dimension_type: dim_types.overworld(),
            dimension_type_id: synchronized_data.dimension_type_id(DIM_OVERWORLD),
            sea_level,
            is_flat,
            spawn_pos: overworld_spawn,
            chunks: Arc::clone(&chunks),
            entity_activation: overworld_config.entity_activation_range,
            chunk_unload_delay_secs: overworld_config.chunk_unload_delay_secs,
            runtime: DimensionRuntime {
                disable_player_movement_check: !overworld_config.player_movement_check,
                disable_elytra_movement_check: !overworld_config.elytra_movement_check,
                prevent_moving_into_unloaded_chunks: overworld_config
                    .prevent_moving_into_unloaded_chunks,
                spawner_nerfed_mobs_should_jump: overworld_config.spawner_nerfed_mobs_should_jump,
                slime_spawn: slime_spawn_config(&overworld_config),
                phantoms_only_attack_insomniacs: Some(
                    overworld_config.phantoms_only_attack_insomniacs,
                ),
                player_insomnia_start_ticks: Some(overworld_config.player_insomnia_start_ticks),
                piglins_guard_chests: Some(overworld_config.piglins_guard_chests),
                zombies_target_turtle_eggs: Some(overworld_config.zombies_target_turtle_eggs),
                zombie_door_breaking_difficulties: Some(
                    overworld_config.zombie_door_breaking_difficulties.clone(),
                ),
                spiders_immune_to_poison_effect: Some(
                    overworld_config.spiders_immune_to_poison_effect,
                ),
                wither_skeleton_immune_to_wither_effect: Some(
                    overworld_config.wither_skeleton_immune_to_wither_effect,
                ),
                inactive_mob_goal_selector_throttle_rate: overworld_config
                    .inactive_mob_goal_selector_throttle_rate,
                ..Default::default()
            },
        };
        let nether_config = config.resolve_world(DIM_THE_NETHER);
        let nether_world = DimensionWorld {
            id: DIM_THE_NETHER.to_owned(),
            dimension_type: nether_dim_type,
            dimension_type_id: synchronized_data.dimension_type_id(DIM_THE_NETHER),
            sea_level: nether_settings.sea_level,
            is_flat: false,
            spawn_pos: NETHER_SPAWN_POS,
            chunks: Arc::clone(&nether_chunks),
            entity_activation: nether_config.entity_activation_range,
            chunk_unload_delay_secs: nether_config.chunk_unload_delay_secs,
            runtime: DimensionRuntime {
                disable_player_movement_check: !nether_config.player_movement_check,
                disable_elytra_movement_check: !nether_config.elytra_movement_check,
                prevent_moving_into_unloaded_chunks: nether_config
                    .prevent_moving_into_unloaded_chunks,
                spawner_nerfed_mobs_should_jump: nether_config.spawner_nerfed_mobs_should_jump,
                slime_spawn: slime_spawn_config(&nether_config),
                phantoms_only_attack_insomniacs: Some(
                    nether_config.phantoms_only_attack_insomniacs,
                ),
                player_insomnia_start_ticks: Some(nether_config.player_insomnia_start_ticks),
                piglins_guard_chests: Some(nether_config.piglins_guard_chests),
                zombies_target_turtle_eggs: Some(nether_config.zombies_target_turtle_eggs),
                zombie_door_breaking_difficulties: Some(
                    nether_config.zombie_door_breaking_difficulties.clone(),
                ),
                spiders_immune_to_poison_effect: Some(
                    nether_config.spiders_immune_to_poison_effect,
                ),
                wither_skeleton_immune_to_wither_effect: Some(
                    nether_config.wither_skeleton_immune_to_wither_effect,
                ),
                inactive_mob_goal_selector_throttle_rate: nether_config
                    .inactive_mob_goal_selector_throttle_rate,
                ..Default::default()
            },
        };
        let end_config = config.resolve_world(DIM_THE_END);
        let end_world = DimensionWorld {
            id: DIM_THE_END.to_owned(),
            dimension_type: end_dim_type,
            dimension_type_id: synchronized_data.dimension_type_id(DIM_THE_END),
            sea_level: end_settings.sea_level,
            is_flat: false,
            spawn_pos: END_SPAWN_POS,
            chunks: Arc::clone(&end_chunks),
            entity_activation: end_config.entity_activation_range,
            chunk_unload_delay_secs: end_config.chunk_unload_delay_secs,
            runtime: DimensionRuntime {
                disable_player_movement_check: !end_config.player_movement_check,
                disable_elytra_movement_check: !end_config.elytra_movement_check,
                prevent_moving_into_unloaded_chunks: end_config.prevent_moving_into_unloaded_chunks,
                spawner_nerfed_mobs_should_jump: end_config.spawner_nerfed_mobs_should_jump,
                slime_spawn: slime_spawn_config(&end_config),
                phantoms_only_attack_insomniacs: Some(end_config.phantoms_only_attack_insomniacs),
                player_insomnia_start_ticks: Some(end_config.player_insomnia_start_ticks),
                piglins_guard_chests: Some(end_config.piglins_guard_chests),
                zombies_target_turtle_eggs: Some(end_config.zombies_target_turtle_eggs),
                zombie_door_breaking_difficulties: Some(
                    end_config.zombie_door_breaking_difficulties.clone(),
                ),
                spiders_immune_to_poison_effect: Some(end_config.spiders_immune_to_poison_effect),
                wither_skeleton_immune_to_wither_effect: Some(
                    end_config.wither_skeleton_immune_to_wither_effect,
                ),
                inactive_mob_goal_selector_throttle_rate: end_config
                    .inactive_mob_goal_selector_throttle_rate,
                ..Default::default()
            },
        };

        let (mut overworld_actor, overworld_handle) = DimensionActor::new(
            overworld_world,
            Arc::clone(&metrics),
            Arc::clone(&next_entity_id),
            internal_shutdown_tx.clone(),
        );
        configure_actor(&mut overworld_actor, &overworld_config, true);

        let (mut nether_actor, nether_handle) = DimensionActor::new(
            nether_world,
            Arc::new(TickMetrics::default()),
            Arc::clone(&next_entity_id),
            internal_shutdown_tx.clone(),
        );
        configure_actor(&mut nether_actor, &nether_config, false);

        let (mut end_actor, end_handle) = DimensionActor::new(
            end_world,
            Arc::new(TickMetrics::default()),
            Arc::clone(&next_entity_id),
            internal_shutdown_tx.clone(),
        );
        configure_actor(&mut end_actor, &end_config, false);

        let router = LevelRouter::new(overworld_handle.clone());
        router.register_dimension(nether_handle.clone());
        router.register_dimension(end_handle.clone());
        let level_handle = LevelHandle::from_router(router.clone());

        let coordinator = ServerCoordinator::new(internal_shutdown_tx.clone()).with_router(router);

        let shared = SharedServerState::new(
            config.clone(),
            chunks,
            level_handle,
            synchronized_data,
            sea_level,
            next_entity_id,
            internal_shutdown_tx,
        )
        .map_err(|e| io::Error::other(format!("failed to initialize server state: {e}")))?
        .with_world_seed(loaded_level_data.seed)
        .with_overworld_spawn(overworld_spawn)
        .with_player_data_dir(player_data_dir)
        .with_dimension_chunks(DIM_THE_NETHER, nether_chunks, nether_settings.sea_level)
        .with_dimension_chunks(DIM_THE_END, end_chunks, end_settings.sea_level);

        let listener = TcpListener::bind(config.bind_addr).await?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            listener,
            local_addr,
            shared: Arc::new(shared),
            overworld_actor,
            overworld_handle,
            secondary_actors: vec![(nether_actor, nether_handle), (end_actor, end_handle)],
            coordinator,
            metrics,
            internal_shutdown_rx,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn metrics(&self) -> Arc<TickMetrics> {
        Arc::clone(&self.metrics)
    }

    /// Read the overworld's resident chunk count while the server runs, without
    /// keeping the world alive after shutdown or exposing mutable chunk handles.
    pub fn overworld_chunk_monitor(&self) -> impl Fn() -> Option<usize> + use<> {
        let chunks = Arc::downgrade(&self.shared.chunks);
        move || chunks.upgrade().map(|c| c.loaded_chunk_count_sync())
    }

    /// Mutable access to the Overworld actor's synchronous `EventBus` for registering listeners before `run`.
    pub fn events_mut(&mut self) -> &mut crate::api::EventBus {
        self.overworld_actor.level_mut().events_mut()
    }

    /// Runs the accept loop and parallel 20 TPS `DimensionActor` tasks until shutdown or `/stop`.
    pub async fn run(mut self, mut external_shutdown: watch::Receiver<bool>) -> io::Result<()> {
        info!(
            addr = %self.local_addr,
            mc = MC_VERSION,
            protocol = PROTOCOL_VERSION,
            world_version = WORLD_VERSION,
            tps = TICKS_PER_SECOND,
            online_mode = self.shared.config.online_mode,
            dimensions = 1 + self.secondary_actors.len(),
            seed = self.shared.world_seed,
            "ZCraft server listening (multi-dimension parallel actors)"
        );

        let shutdown_rx = self.internal_shutdown_rx.clone();
        self.coordinator
            .register_and_spawn_actor(self.overworld_actor, self.overworld_handle);
        for (actor, handle) in self.secondary_actors {
            self.coordinator.register_and_spawn_actor(actor, handle);
        }
        let coordinator_task = tokio::spawn(self.coordinator.run_event_loop(shutdown_rx.clone()));

        loop {
            tokio::select! {
                accepted = self.listener.accept() => {
                    match accepted {
                        Ok((stream, peer)) => {
                            let shared = Arc::clone(&self.shared);
                            let conn_shutdown = shutdown_rx.clone();
                            tokio::spawn(async move {
                                let _ = connection::handle_connection(stream, peer, shared, conn_shutdown).await;
                            });
                        }
                        Err(e) => {
                            warn!(error = %e, "failed to accept TCP connection");
                        }
                    }
                }
                changed = external_shutdown.changed() => {
                    if changed.is_err() || *external_shutdown.borrow() {
                        self.shared.request_shutdown();
                        break;
                    }
                }
                changed = self.internal_shutdown_rx.changed() => {
                    if changed.is_err() || *self.internal_shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }

        let _ = coordinator_task.await;
        info!("ZCraft server stopped");
        Ok(())
    }
}

/// Applies the resolved per-dimension Anti-Xray configuration to a `ChunkManager`.
fn apply_anti_xray(chunks: ChunkManager, config: &ServerConfig, dimension: &str) -> ChunkManager {
    let anti_xray = config.resolve_world(dimension).anti_xray;
    if !anti_xray.enabled {
        return chunks;
    }
    let engine = AntiXrayEngine::new(&anti_xray, dimension);
    if engine.is_enabled() {
        info!(
            dimension,
            mode = ?anti_xray.mode,
            max_y = anti_xray.max_y,
            "Anti-Xray enabled"
        );
    }
    chunks.with_anti_xray(engine)
}

async fn is_spawn_obstructed(chunks: &ChunkManager, pos: BlockPos) -> bool {
    let Ok(handle) = chunks.get_or_load_chunk(pos.chunk_pos()).await else {
        return false;
    };
    let (lx, _, lz) = pos.section_local();
    let light_table = BlockLightTable::global();
    let chunk = handle.read().expect("chunk lock poisoned");
    let feet = chunk.get_block(usize::from(lx), pos.y, usize::from(lz));
    let head = chunk.get_block(usize::from(lx), pos.y + 1, usize::from(lz));
    light_table.is_solid(feet) || light_table.is_solid(head)
}

/// Vanilla `MinecraftServer.setInitialSpawn` world spawn determination:
/// 1. Ask the generator for its spawn origin chunk (`ChunkGenerator#getOrigin`, i.e. the
///    climate-fitness `NoiseSpawnFinder` result for vanilla noise worlds, `(0, 0)` otherwise)
///    and start at that chunk's center column at the generator's `getSpawnHeight` Y.
/// 2. Walk the vanilla 11x11 chunk spiral (offsets within `-5..=5`) around the origin chunk
///    and return the first `PlayerSpawnFinder.getSpawnPosInChunk` surface standing position.
///    Chunks are only materialized one at a time in spiral order (no eager 49-chunk sweep);
///    valid land chunks normally succeed on the very first column of the first chunk.
async fn find_vanilla_world_spawn(chunks: &ChunkManager, min_y: i32, height: i32) -> BlockPos {
    let generator = chunks.generator();
    let spawn_chunk = generator.spawn_origin_chunk();
    let spawn_height = generator.spawn_height(min_y, height).max(min_y);
    let initial = BlockPos::new(spawn_chunk.x * 16 + 8, spawn_height, spawn_chunk.z * 16 + 8);

    for (x_off, z_off) in vanilla_spawn_chunk_offsets() {
        let cpos = ChunkPos::new(spawn_chunk.x + x_off, spawn_chunk.z + z_off);
        if let Ok(handle) = chunks.get_or_load_chunk(cpos).await {
            let found = {
                let chunk = handle.read().expect("chunk lock poisoned");
                chunk.find_spawn_pos_in_chunk()
            };
            if let Some(found) = found {
                return found;
            }
        }
    }

    initial
}

/// Exact vanilla `MinecraftServer.setInitialSpawn` chunk spiral: 121 `(dx, dz)` offsets in
/// `-5..=5` starting at `(0, 0)`, then right/up rings.
fn vanilla_spawn_chunk_offsets() -> Vec<(i32, i32)> {
    let mut offsets = Vec::with_capacity(121);
    let mut x_off = 0i32;
    let mut z_off = 0i32;
    let mut dx = 0i32;
    let mut dz = -1i32;
    for _ in 0..121 {
        if (-5..=5).contains(&x_off) && (-5..=5).contains(&z_off) {
            offsets.push((x_off, z_off));
        }
        if x_off == z_off || (x_off < 0 && x_off == -z_off) || (x_off > 0 && x_off == 1 - z_off) {
            let old_dx = dx;
            dx = -dz;
            dz = old_dx;
        }
        x_off += dx;
        z_off += dz;
    }
    offsets
}

#[cfg(test)]
mod spawn_tests {
    use super::vanilla_spawn_chunk_offsets;

    #[test]
    fn vanilla_spawn_chunk_spiral_visits_11x11_square_in_order() {
        let offsets = vanilla_spawn_chunk_offsets();
        assert_eq!(offsets.len(), 121);
        assert_eq!(
            &offsets[..8],
            &[
                (0, 0),
                (1, 0),
                (1, 1),
                (0, 1),
                (-1, 1),
                (-1, 0),
                (-1, -1),
                (0, -1)
            ]
        );
        assert_eq!(offsets[120], (5, -5));
        let unique: std::collections::HashSet<_> = offsets.iter().copied().collect();
        assert_eq!(unique.len(), 121);
    }
}
