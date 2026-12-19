use std::path::PathBuf;

use tokio::sync::watch;
use tracing::info;
use tracing_subscriber::EnvFilter;

use zcraft::server::{ZCraftConfig, ZCraftServer};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config_path = parse_config_path();
    let layered = ZCraftConfig::load_or_create(&config_path).map_err(|e| {
        std::io::Error::other(format!("failed to load {}: {e}", config_path.display()))
    })?;
    let runtime_cfg = layered.to_server_config();
    info!(
        config = %config_path.display(),
        generator = ?runtime_cfg.generator,
        seed = runtime_cfg.seed,
        world_dir = ?runtime_cfg.world_dir,
        "loaded ZCraft configuration"
    );

    let server = ZCraftServer::bind(runtime_cfg).await?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = shutdown_tx.send(true);
        }
    });

    server.run(shutdown_rx).await
}

fn parse_config_path() -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config"
            && let Some(path) = args.next()
        {
            return PathBuf::from(path);
        }
    }
    PathBuf::from("zcraft.toml")
}
