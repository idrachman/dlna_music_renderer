mod renderer;
mod ssdp;
mod upnp;

use std::{net::SocketAddr, sync::Arc};

use anyhow::Context;
use renderer::Renderer;
use tokio::net::TcpListener;
use tracing::info;
use uuid::Uuid;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_target(false).init();

    let uuid = Uuid::new_v4().to_string();
    let renderer = Arc::new(Renderer::new(uuid.clone()));
    let app = upnp::router(renderer);
    let listener = TcpListener::bind("0.0.0.0:49494")
        .await
        .context("binding the UPnP HTTP server")?;
    let address: SocketAddr = listener.local_addr()?;

    tokio::spawn(async move {
        if let Err(error) = ssdp::run(uuid, address.port()).await {
            tracing::error!(%error, "SSDP responder stopped");
        }
    });

    info!(%address, "DLNA renderer control server listening");
    axum::serve(listener, app).await?;
    Ok(())
}
