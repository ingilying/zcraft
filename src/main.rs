use std::path::PathBuf;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::watch;
use tracing::info;
use tracing_subscriber::EnvFilter;

use zcraft::core::{MC_VERSION, PROTOCOL_VERSION, TICKS_PER_SECOND};
use zcraft::server::{ZCraftConfig, ZCraftServer};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    if wants_version() {
        println!(
            "zcraft {} (Minecraft {}, protocol {})",
            env!("CARGO_PKG_VERSION"),
            MC_VERSION,
            PROTOCOL_VERSION
        );
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let eula_path = PathBuf::from(zcraft::server::EULA_FILE_NAME);
    if let Err(e) = zcraft::server::check_eula(&eula_path) {
        tracing::error!("{e}");
        std::process::exit(1);
    }

    let config_path = parse_config_path();
    let layered = ZCraftConfig::load_or_create(&config_path).map_err(|e| {
        std::io::Error::other(format!("failed to load {}: {e}", config_path.display()))
    })?;
    let runtime_cfg = layered.to_server_config();
    info!(
        version = env!("CARGO_PKG_VERSION"),
        config = %config_path.display(),
        bind_addr = %runtime_cfg.bind_addr,
        generator = ?runtime_cfg.generator,
        seed = ?runtime_cfg.seed,
        world_dir = ?runtime_cfg.world_dir,
        "loaded ZCraft configuration"
    );

    let server = ZCraftServer::bind(runtime_cfg).await?;
    let metrics = server.metrics();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let ctrl_c_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = ctrl_c_tx.send(true);
        }
    });

    // Lightweight interactive stdin console (`stop`, `tps`, `help`); exits cleanly on EOF.
    let console_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let cmd = line.trim().trim_start_matches('/').to_ascii_lowercase();
            match cmd.as_str() {
                "" => {}
                "stop" | "quit" | "exit" => {
                    info!("console requested server shutdown");
                    let _ = console_tx.send(true);
                    break;
                }
                "tps" => {
                    let snap = metrics.snapshot();
                    info!(
                        tps = format!("{:.1}/{}", snap.tps, TICKS_PER_SECOND),
                        mspt = format!("{:.2}ms", snap.last_mspt),
                        avg_mspt = format!("{:.2}ms", snap.avg_mspt),
                        ticks = snap.ticks,
                        "server tick metrics"
                    );
                }
                "perf" => {
                    info!("{}", metrics.format_perf_report(None));
                }
                "help" => {
                    info!("console commands: help, tps, perf, stop");
                }
                other => {
                    info!(
                        command = other,
                        "unknown console command (available: help, tps, perf, stop; in-game commands require OP in zcraft.toml)"
                    );
                }
            }
        }
    });

    server.run(shutdown_rx).await
}

fn wants_version() -> bool {
    std::env::args()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
}

fn parse_config_path() -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config"
            && let Some(path) = args.next()
        {
            return PathBuf::from(path);
        }
        if let Some(path) = arg.strip_prefix("--config=")
            && !path.is_empty()
        {
            return PathBuf::from(path);
        }
    }
    PathBuf::from("zcraft.toml")
}
