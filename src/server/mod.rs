//! Async Minecraft server runtime (`net.minecraft.server`).

pub mod auth;
pub mod command;
pub mod config;
pub mod connection;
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
    MC_VERSION, PROTOCOL_VERSION, RuntimeSynchronizedData, TICKS_PER_SECOND, WORLD_VERSION,
};
use crate::world::{
    AntiXrayEngine, BiomeSpawnTable, ChunkGenerator, ChunkManager, DIM_OVERWORLD, DIM_THE_END,
    DIM_THE_NETHER, DimensionNoiseSettings, DimensionTypeRegistry, EndChunkGenerator,
    GameplayDataPack, LevelData, NetherChunkGenerator, NoiseChunkGenerator, OverworldDataPack,
    StructureRegistry, SuperflatGenerator, VoidGenerator, dimension_region_dir,
};

pub use auth::{DEFAULT_SESSION_SERVER_URL, MojangAuthClient, VerifiedProfile};
pub use command::{CommandTree, execute_command, permission};
pub use config::{
    AntiXrayConfig, AntiXrayMode, ConfigError, EntityActivationConfig, GeneratorKind,
    GlobalServerConfig, ServerConfig, WorldDefaultsConfig, WorldOverrideConfig, ZCraftConfig,
};
pub use connection::SharedServerState;
pub use level::{
    CoordinatorEvent, CrossDimensionTransfer, DEFAULT_REGION_MERGE_DISTANCE, DimensionActor,
    DimensionHandle, DimensionMessage, DimensionRuntime, DimensionSummary, DimensionWorld,
    END_SPAWN_POS, LevelAction, LevelHandle, LevelRouter, NETHER_SPAWN_POS, OutboundPacket,
    PacketBroadcaster, RegionEntitySnapshot, RegionPartitioner, RegionScheduler, RegionTickDelta,
    RegionWorkItem, SPAWN_POS, ServerCoordinator, ServerLevel, SpatialEntityTracker, TickRegion,
    TrackedEntity, TrackerSyncDiff, wrap_in_bundles,
};
pub use tick::{LevelPerfStats, PerfSnapshot, TickMetrics};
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

        let overworld_dim_type = dim_types.overworld();
        let generator: Arc<dyn ChunkGenerator> = match config.generator {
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
                let mut noise_gen =
                    NoiseChunkGenerator::from_datapack(config.seed, overworld_pack, structures);
                if let Some(dir) = &local_datapack_dir {
                    noise_gen = noise_gen.with_vanilla_density_pipeline(dir);
                }
                Arc::new(noise_gen)
            }
        };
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

        // Initialize Nether (`DIM-1/region`) and The End (`DIM1/region`) dimensions
        let nether_dim_type = dim_types.nether();
        let nether_settings = match &vanilla_data_dir {
            Some(d) => DimensionNoiseSettings::load_from_datapack(d, "nether")
                .unwrap_or_else(DimensionNoiseSettings::nether_default),
            None => DimensionNoiseSettings::embedded("nether")
                .unwrap_or_else(DimensionNoiseSettings::nether_default),
        };
        let mut nether_noise =
            NetherChunkGenerator::new(config.seed, &nether_dim_type, &nether_settings);
        if let Some(dir) = &local_datapack_dir {
            nether_noise = nether_noise.with_vanilla_density_pipeline(dir);
        }
        let nether_gen: Arc<dyn ChunkGenerator> = Arc::new(nether_noise);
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

        let end_dim_type = dim_types.the_end();
        let end_settings = match &vanilla_data_dir {
            Some(d) => DimensionNoiseSettings::load_from_datapack(d, "end")
                .unwrap_or_else(DimensionNoiseSettings::end_default),
            None => DimensionNoiseSettings::embedded("end")
                .unwrap_or_else(DimensionNoiseSettings::end_default),
        };
        let mut end_noise = EndChunkGenerator::new(config.seed, &end_dim_type, &end_settings);
        if let Some(dir) = &local_datapack_dir {
            end_noise = end_noise.with_vanilla_density_pipeline(dir);
        }
        let end_gen: Arc<dyn ChunkGenerator> = Arc::new(end_noise);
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
        let gameplay = Arc::new(match &vanilla_data_dir {
            Some(dir) => GameplayDataPack::load_from_datapack(dir),
            None => GameplayDataPack::embedded(),
        });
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

        let (loaded_level_data, level_dat_path) =
            if let Some(level_dat_path) = config.level_dat_path() {
                let level_name = config
                    .world_dir
                    .as_ref()
                    .and_then(|d| d.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("world")
                    .to_owned();
                let defaults = LevelData {
                    level_name,
                    seed: config.seed,
                    ..Default::default()
                };
                let loaded = LevelData::load_or_create(&level_dat_path, defaults)
                    .map_err(|e| io::Error::other(format!("failed to load level.dat: {e}")))?;
                (loaded, Some(level_dat_path))
            } else {
                let defaults = LevelData {
                    seed: config.seed,
                    ..Default::default()
                };
                (defaults, None)
            };

        let configure_actor = |actor: &mut DimensionActor, save_level_dat: bool| {
            let lvl = actor.level_mut();
            lvl.set_gameplay_data(Arc::clone(&gameplay));
            if let Some(table) = &spawn_table {
                lvl.set_spawn_table(Arc::clone(table));
            }
            lvl.enforce_op = config.enforce_op;
            for op in &config.ops {
                lvl.add_op(op.clone());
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

        let overworld_world = DimensionWorld {
            id: DIM_OVERWORLD.to_owned(),
            dimension_type: dim_types.overworld(),
            dimension_type_id: synchronized_data.dimension_type_id(DIM_OVERWORLD),
            sea_level,
            is_flat: matches!(config.generator, GeneratorKind::Superflat),
            spawn_pos: SPAWN_POS,
            chunks: Arc::clone(&chunks),
            entity_activation: config.resolve_world(DIM_OVERWORLD).entity_activation_range,
            chunk_unload_delay_secs: config.resolve_world(DIM_OVERWORLD).chunk_unload_delay_secs,
            runtime: DimensionRuntime::default(),
        };
        let nether_world = DimensionWorld {
            id: DIM_THE_NETHER.to_owned(),
            dimension_type: nether_dim_type,
            dimension_type_id: synchronized_data.dimension_type_id(DIM_THE_NETHER),
            sea_level: nether_settings.sea_level,
            is_flat: false,
            spawn_pos: NETHER_SPAWN_POS,
            chunks: nether_chunks,
            entity_activation: config.resolve_world(DIM_THE_NETHER).entity_activation_range,
            chunk_unload_delay_secs: config.resolve_world(DIM_THE_NETHER).chunk_unload_delay_secs,
            runtime: DimensionRuntime::default(),
        };
        let end_world = DimensionWorld {
            id: DIM_THE_END.to_owned(),
            dimension_type: end_dim_type,
            dimension_type_id: synchronized_data.dimension_type_id(DIM_THE_END),
            sea_level: end_settings.sea_level,
            is_flat: false,
            spawn_pos: END_SPAWN_POS,
            chunks: end_chunks,
            entity_activation: config.resolve_world(DIM_THE_END).entity_activation_range,
            chunk_unload_delay_secs: config.resolve_world(DIM_THE_END).chunk_unload_delay_secs,
            runtime: DimensionRuntime::default(),
        };

        let (mut overworld_actor, overworld_handle) = DimensionActor::new(
            overworld_world,
            Arc::clone(&metrics),
            Arc::clone(&next_entity_id),
            internal_shutdown_tx.clone(),
        );
        configure_actor(&mut overworld_actor, true);

        let (mut nether_actor, nether_handle) = DimensionActor::new(
            nether_world,
            Arc::new(TickMetrics::default()),
            Arc::clone(&next_entity_id),
            internal_shutdown_tx.clone(),
        );
        configure_actor(&mut nether_actor, false);

        let (mut end_actor, end_handle) = DimensionActor::new(
            end_world,
            Arc::new(TickMetrics::default()),
            Arc::clone(&next_entity_id),
            internal_shutdown_tx.clone(),
        );
        configure_actor(&mut end_actor, false);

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
        .map_err(|e| io::Error::other(format!("failed to initialize server state: {e}")))?;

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
