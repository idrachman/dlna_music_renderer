mod config;
mod didl;
mod net;
mod renderer;
mod ssdp;
mod upnp;
mod xml;

use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context;
use config::Config;
use renderer::Renderer;
use tokio::{net::TcpListener, sync::watch};
use tracing::{error, info};

/// How long to wait for SSDP byebye messages to go out on shutdown.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_target(false).init();

    let config_path = Config::default_path();
    let config = Config::load_or_create(&config_path)?;
    info!(name = %config.friendly_name, uuid = %config.uuid, settings = %config_path.display(), "starting renderer");

    let renderer = Arc::new(Renderer::new(
        config.uuid.clone(),
        config.friendly_name.clone(),
    ));
    tokio::spawn(persist_friendly_name(
        renderer.subscribe_friendly_name(),
        config.clone(),
        config_path,
    ));

    let events = upnp::EventHub::new(Arc::clone(&renderer));
    tokio::spawn(Arc::clone(&events).run());

    let app = upnp::router(Arc::clone(&renderer), events);
    let listener = TcpListener::bind(("0.0.0.0", config.http_port))
        .await
        .with_context(|| format!("binding the UPnP HTTP server to port {}", config.http_port))?;
    let address: SocketAddr = listener.local_addr()?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let ssdp = tokio::spawn(ssdp::run(
        ssdp::SsdpConfig {
            uuid: config.uuid.clone(),
            http_port: address.port(),
            advertise_ip: config.advertise_ip,
        },
        renderer.subscribe_friendly_name(),
        shutdown_rx,
    ));

    info!(%address, "DLNA renderer control server listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            info!("shutting down");
        })
        .await?;

    let _ = shutdown_tx.send(true);
    match tokio::time::timeout(SHUTDOWN_GRACE, ssdp).await {
        Ok(Ok(Err(error))) => error!(%error, "SSDP responder stopped"),
        Ok(Err(error)) => error!(%error, "SSDP task failed"),
        _ => {}
    }
    Ok(())
}

/// Writes the renderer name back to the settings file whenever it changes,
/// so a rename made at runtime survives restarts.
async fn persist_friendly_name(
    mut names: watch::Receiver<String>,
    mut config: Config,
    path: PathBuf,
) {
    while names.changed().await.is_ok() {
        config.friendly_name = names.borrow_and_update().clone();
        match config.save(&path) {
            Ok(()) => info!(name = %config.friendly_name, "renderer name saved"),
            Err(error) => error!(%error, "could not save renderer name"),
        }
    }
}
