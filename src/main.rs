mod audio;
mod config;
mod didl;
mod frontend;
mod net;
mod renderer;
mod service;
mod ssdp;
mod upnp;
mod xml;

use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context;
use config::Config;
use frontend::ExitRequest;
use renderer::Renderer;
use tokio::{
    net::TcpListener,
    sync::{Mutex, watch},
};
use tracing::{error, info, warn};

/// How long to wait for SSDP byebye messages and the player on shutdown.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().skip(1).any(|arg| arg == "--list-devices") {
        print_device_list();
        return Ok(());
    }

    tracing_subscriber::fmt().with_target(false).init();

    let config_path = Config::default_path()?;
    let config = Config::load_or_create(&config_path)?;
    let shared_config = Arc::new(Mutex::new(config.clone()));
    info!(version = env!("CARGO_PKG_VERSION"), name = %config.friendly_name, uuid = %config.uuid, settings = %config_path.display(), "starting renderer");

    let systemd_service = service::systemd_service();
    match &systemd_service {
        Some(service) => info!(
            unit = %service.unit,
            "running as a systemd service; Shutdown on the settings page is off, stop it with: {}",
            service.stop_command()
        ),
        None => info!("not running as a systemd service"),
    }

    check_output_device(&config.audio);
    info!("{}", config.audio.dop_status());
    info!("{}", config.audio.exclusive_status());

    let (player, player_inbox) = audio::channel();
    let renderer = Renderer::new(
        config.uuid.clone(),
        config.friendly_name.clone(),
        player.clone(),
    );
    let renderer = Arc::new(renderer.with_dop(config.audio.dop_enabled()));
    let player_thread = audio::spawn(player_inbox, config.audio.clone(), Arc::clone(&renderer))
        .context("starting the player thread")?;
    tokio::spawn(persist_friendly_name(
        renderer.subscribe_friendly_name(),
        Arc::clone(&shared_config),
        config_path.clone(),
    ));

    let openhome_playlist = upnp::OpenHomePlaylist::new(Arc::clone(&renderer));
    let events = upnp::EventHub::new(Arc::clone(&renderer), Arc::clone(&openhome_playlist));
    tokio::spawn(Arc::clone(&events).run());

    let (exit_tx, exit_rx) = watch::channel(None);
    let mut graceful_exit_rx = exit_rx.clone();
    let app = upnp::router(
        Arc::clone(&renderer),
        events,
        Arc::clone(&openhome_playlist),
    )
    .merge(frontend::router(
        Arc::clone(&renderer),
        openhome_playlist,
        Arc::clone(&shared_config),
        config_path,
        exit_tx,
        systemd_service,
    ));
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

    // The listener is bound to every interface (0.0.0.0); log the address
    // SSDP advertises, since that is the one other devices actually use.
    let lan_ip = config.advertise_ip.unwrap_or_else(net::primary_ipv4);
    let lan_address = SocketAddr::new(lan_ip.into(), address.port());
    info!(address = %lan_address, "DLNA renderer control server listening on all interfaces");
    println!("Renderer name: {}", renderer.friendly_name());
    println!("Renderer address: http://localhost:{}", address.port());
    println!(
        "To access the web configurator use: http://localhost:{}",
        address.port()
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => info!("shutting down"),
                result = graceful_exit_rx.changed() => {
                    match result.ok().and(*graceful_exit_rx.borrow()) {
                        Some(ExitRequest::Restart) => info!("restarting"),
                        Some(ExitRequest::Shutdown) => info!("shutting down"),
                        None => {}
                    }
                }
            }
        })
        .await?;

    let restart_requested = *exit_rx.borrow() == Some(ExitRequest::Restart);
    let _ = shutdown_tx.send(true);
    match tokio::time::timeout(SHUTDOWN_GRACE, ssdp).await {
        Ok(Ok(Err(error))) => error!(%error, "SSDP responder stopped"),
        Ok(Err(error)) => error!(%error, "SSDP task failed"),
        _ => {}
    }

    // Let the player release the audio device before exiting.
    player.send(audio::Command::Shutdown);
    let _ = tokio::time::timeout(
        SHUTDOWN_GRACE,
        tokio::task::spawn_blocking(move || player_thread.join()),
    )
    .await;

    if restart_requested {
        let executable =
            std::env::current_exe().context("locating renderer executable for restart")?;
        std::process::Command::new(executable)
            .args(std::env::args_os().skip(1))
            .spawn()
            .context("starting renderer again")?;
    }
    Ok(())
}

/// Writes the renderer name back to the settings file whenever it changes,
/// so a rename made at runtime survives restarts.
async fn persist_friendly_name(
    mut names: watch::Receiver<String>,
    config: Arc<Mutex<Config>>,
    path: PathBuf,
) {
    while names.changed().await.is_ok() {
        let name = names.borrow_and_update().clone();
        let mut config = config.lock().await;
        config.friendly_name = name;
        match config.save(&path) {
            Ok(()) => info!(name = %config.friendly_name, "renderer name saved"),
            Err(error) => error!(%error, "could not save renderer name"),
        }
    }
}

/// `--list-devices`: prints every output device that can be assigned to
/// `[audio] output_device`, with the formats it can play bit-perfect.
fn print_device_list() {
    for backend in audio::available_backends() {
        println!(
            "{} output devices (backend = \"{}\"):
",
            backend.config_name().to_uppercase(),
            backend.config_name()
        );
        let devices = match audio::list_devices(backend) {
            Ok(devices) => devices,
            Err(error) => {
                println!(
                    "  could not list devices: {error:#}
"
                );
                continue;
            }
        };
        if devices.is_empty() {
            println!(
                "  none found
"
            );
        }
        for device in devices {
            let default = if device.is_default {
                "   (system default)"
            } else {
                ""
            };
            println!("  output_device = {:?}{default}", device.name);
            match device.bit_perfect_formats {
                Some(formats) if formats.is_empty() => println!(
                    "      no exclusive-mode formats reported (device busy, or exclusive mode disabled)"
                ),
                Some(formats) => {
                    println!("      bit-perfect stereo formats:");
                    for support in formats {
                        let bits: Vec<String> = support.bits.iter().map(u16::to_string).collect();
                        println!(
                            "        {:>9}  {}-bit",
                            format_rate(support.sample_rate),
                            bits.join("/")
                        );
                    }
                }
                None => {}
            }
            println!();
        }
    }
}

/// 44100 -> "44.1 kHz", 48000 -> "48 kHz".
fn format_rate(hz: u32) -> String {
    if hz.is_multiple_of(1000) {
        format!("{} kHz", hz / 1000)
    } else {
        format!("{:.1} kHz", f64::from(hz) / 1000.0)
    }
}

/// Warns at startup when `output_device` names a device that does not exist,
/// instead of failing later on the first Play.
fn check_output_device(audio: &config::AudioConfig) {
    let devices = match audio::list_devices(audio.backend) {
        Ok(devices) => devices,
        Err(error) => return warn!(%error, "could not list audio devices"),
    };
    match &audio.output_device {
        Some(name) if devices.iter().any(|device| &device.name == name) => {
            info!(device = %name, "audio output device");
        }
        Some(name) => warn!(
            device = %name,
            "output_device not found; run with --list-devices to see valid names"
        ),
        None => {
            let default = devices.iter().find(|device| device.is_default);
            info!(
                device = default.map_or("(none)", |device| device.name.as_str()),
                "no output_device set, using the system default"
            );
        }
    }
}
