use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::Html,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, watch};

use crate::{
    audio::{self, DeviceInfo},
    config::{AudioBackend, Config, DEFAULT_HTTP_PORT, DeviceAccess},
    renderer::{
        ControlProtocol, Renderer, TransportSnapshot, TransportState, validate_friendly_name,
    },
    service::SystemdService,
    upnp::OpenHomePlaylist,
};

mod queue;

const INDEX_HTML: &str = include_str!("index.html");
const STYLES_CSS: &str = include_str!("styles.css");
const APP_JS: &str = include_str!("app.js");
const OPENHOME_PNG: &[u8] = include_bytes!("openhome.png");
const UPNP_PNG: &[u8] = include_bytes!("upnp.png");

/// What the web page asked the process to do when the HTTP server stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitRequest {
    Restart,
    Shutdown,
}

#[derive(Clone)]
struct FrontendState {
    renderer: Arc<Renderer>,
    playlist: Arc<OpenHomePlaylist>,
    /// Different on every launch, so a page left open across a restart
    /// cannot mistake the new queue for the one it has.
    instance: Arc<str>,
    config: Arc<Mutex<Config>>,
    config_path: PathBuf,
    exit: watch::Sender<Option<ExitRequest>>,
    /// Set when running as a systemd service on Linux. Shutdown is then
    /// refused: the service manager would only start the renderer again.
    service: Option<Arc<SystemdService>>,
}

#[derive(Serialize)]
struct ConfigResponse {
    version: &'static str,
    supported_formats: Vec<String>,
    renderer_name: String,
    renderer_port: u16,
    default_port: u16,
    backend: String,
    output_device: Option<String>,
    /// The DoP switch as saved.
    dop: bool,
    /// Whether DSD is actually accepted: off while WASAPI is shared.
    dop_enabled: bool,
    /// Whether the saved device is held exclusively, as it will really be.
    exclusive: bool,
    /// The WASAPI Exclusive mode switch as saved.
    exclusive_setting: bool,
    /// Exclusive, but the sample format may be changed on the way.
    may_convert: bool,
    available_backends: Vec<String>,
    /// The settings file actually in use, e.g.
    /// `/etc/dlna_music_renderer/renderer.toml` for the Linux service.
    config_path: String,
    /// How to stop the renderer when it runs as a systemd service, in which
    /// case the Shutdown button is turned off. `null` otherwise.
    service_stop_command: Option<String>,
}

#[derive(Deserialize)]
struct ConfigUpdate {
    renderer_name: String,
    renderer_port: u16,
    backend: AudioBackend,
    output_device: Option<String>,
    dop: bool,
    /// Only WASAPI can turn it off; the other backends store `true`.
    #[serde(default = "exclusive_by_default")]
    exclusive: bool,
}

fn exclusive_by_default() -> bool {
    true
}

#[derive(Deserialize)]
struct DeviceQuery {
    backend: AudioBackend,
}

#[derive(Serialize)]
struct DeviceResponse {
    name: String,
    is_default: bool,
    /// `Exclusive`, `Shared` and so on. Only ALSA devices differ.
    access: Option<&'static str>,
}

fn device_response(backend: AudioBackend, device: DeviceInfo) -> DeviceResponse {
    DeviceResponse {
        access: (backend == AudioBackend::Alsa)
            .then(|| backend.device_access(Some(&device.name)).label()),
        name: device.name,
        is_default: device.is_default,
    }
}

/// The current track, from the metadata the control point sent.
#[derive(Debug, PartialEq, Serialize)]
struct NowPlayingResponse {
    /// `playing`, `paused`, `stopped`, or `idle` when no track is set.
    state: &'static str,
    title: Option<String>,
    artist: Option<String>,
    duration_seconds: Option<u64>,
    /// How far into the track playback is, for the progress bar.
    position_seconds: u64,
    /// The format the decoder found, e.g. `FLAC 16-bit 44.1 kHz`.
    format: Option<String>,
    /// Why the track could not be played, when it could not.
    error: Option<String>,
    /// `openhome` or `upnp`: the protocol that last drove playback.
    protocol: Option<&'static str>,
}

#[derive(Deserialize)]
struct QueueQuery {
    version: Option<String>,
}

#[derive(Serialize)]
struct ApiError {
    error: String,
}

type ApiResult<T> = Result<T, (StatusCode, Json<ApiError>)>;

pub fn router(
    renderer: Arc<Renderer>,
    playlist: Arc<OpenHomePlaylist>,
    config: Arc<Mutex<Config>>,
    config_path: PathBuf,
    exit_tx: watch::Sender<Option<ExitRequest>>,
    service: Option<SystemdService>,
) -> Router {
    let state = FrontendState {
        renderer,
        playlist,
        instance: uuid::Uuid::new_v4().to_string().into(),
        config,
        config_path,
        exit: exit_tx,
        service: service.map(Arc::new),
    };

    Router::new()
        .route("/", get(index))
        .route("/assets/styles.css", get(styles))
        .route("/assets/app.js", get(script))
        .route("/assets/openhome.png", get(openhome_logo))
        .route("/assets/upnp.png", get(upnp_logo))
        .route("/api/config", get(get_config).put(update_config))
        .route("/api/devices", get(get_devices))
        .route("/api/now-playing", get(get_now_playing))
        .route("/api/queue", get(get_queue))
        .route("/api/restart", post(restart))
        .route("/api/shutdown", post(shutdown))
        .with_state(state)
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn styles() -> ([(&'static str, &'static str); 1], &'static str) {
    ([("content-type", "text/css; charset=utf-8")], STYLES_CSS)
}

async fn script() -> ([(&'static str, &'static str); 1], &'static str) {
    ([("content-type", "text/javascript; charset=utf-8")], APP_JS)
}

async fn openhome_logo() -> ([(&'static str, &'static str); 1], &'static [u8]) {
    ([("content-type", "image/png")], OPENHOME_PNG)
}

async fn upnp_logo() -> ([(&'static str, &'static str); 1], &'static [u8]) {
    ([("content-type", "image/png")], UPNP_PNG)
}

async fn get_config(State(state): State<FrontendState>) -> Json<ConfigResponse> {
    let config = state.config.lock().await;
    Json(config_response(
        &config,
        &state.config_path,
        state.service.as_deref(),
    ))
}

fn config_response(
    config: &Config,
    config_path: &Path,
    service: Option<&SystemdService>,
) -> ConfigResponse {
    ConfigResponse {
        version: env!("CARGO_PKG_VERSION"),
        supported_formats: audio::SUPPORTED_FORMATS
            .iter()
            .map(|format| (*format).to_owned())
            .collect(),
        renderer_name: config.friendly_name.clone(),
        renderer_port: config.http_port,
        default_port: DEFAULT_HTTP_PORT,
        backend: config.audio.backend.config_name().to_owned(),
        output_device: config.audio.output_device.clone(),
        dop: config.audio.dop,
        dop_enabled: config.audio.dop_enabled(),
        exclusive: config.audio.access() != DeviceAccess::Shared,
        exclusive_setting: config.audio.exclusive,
        may_convert: config.audio.access() == DeviceAccess::ExclusiveMayConvert,
        available_backends: audio::available_backends()
            .into_iter()
            .map(|backend| backend.config_name().to_owned())
            .collect(),
        config_path: config_path.display().to_string(),
        service_stop_command: service.map(SystemdService::stop_command),
    }
}

async fn get_now_playing(State(state): State<FrontendState>) -> Json<NowPlayingResponse> {
    Json(now_playing_response(
        &state.renderer.snapshot(),
        state.renderer.controller(),
    ))
}

async fn get_queue(
    State(state): State<FrontendState>,
    Query(query): Query<QueueQuery>,
) -> Json<queue::QueueResponse> {
    Json(queue::queue_response(
        &state.playlist,
        state.renderer.controller(),
        &state.instance,
        query.version.as_deref(),
    ))
}

fn now_playing_response(
    snapshot: &TransportSnapshot,
    controller: Option<ControlProtocol>,
) -> NowPlayingResponse {
    let track = snapshot.track.as_ref();
    NowPlayingResponse {
        state: match snapshot.state {
            TransportState::NoMedia => "idle",
            TransportState::Stopped => "stopped",
            TransportState::Playing => "playing",
            TransportState::Paused => "paused",
        },
        title: track.and_then(|track| track.title.clone()),
        artist: track.and_then(|track| track.artist.clone()),
        duration_seconds: snapshot.duration_seconds(),
        position_seconds: snapshot.position_seconds,
        format: snapshot.decoded_format.clone(),
        error: snapshot.failure.clone(),
        protocol: controller.map(|protocol| match protocol {
            ControlProtocol::OpenHome => "openhome",
            ControlProtocol::UpnpAv => "upnp",
        }),
    }
}

async fn restart(State(state): State<FrontendState>) -> ApiResult<Json<serde_json::Value>> {
    request_exit(&state, ExitRequest::Restart);
    Ok(Json(serde_json::json!({
        "message": "Renderer is restarting."
    })))
}

async fn shutdown(State(state): State<FrontendState>) -> ApiResult<Json<serde_json::Value>> {
    if let Some(service) = &state.service {
        return Err(api_error(
            StatusCode::CONFLICT,
            format!(
                "The renderer runs as the service {}, which would start it again. Stop it with: {}",
                service.unit,
                service.stop_command()
            ),
        ));
    }
    request_exit(&state, ExitRequest::Shutdown);
    Ok(Json(serde_json::json!({
        "message": "Renderer is shutting down."
    })))
}

/// Signals `main` to stop the server after a short delay, so this request's
/// response reaches the browser first.
fn request_exit(state: &FrontendState, request: ExitRequest) {
    let exit = state.exit.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if let Err(error) = exit.send(Some(request)) {
            tracing::error!(%error, ?request, "could not request application exit");
        }
    });
}

async fn get_devices(Query(query): Query<DeviceQuery>) -> ApiResult<Json<Vec<DeviceResponse>>> {
    let devices = devices_for_backend(query.backend).await?;
    Ok(Json(
        devices
            .into_iter()
            .map(|device| device_response(query.backend, device))
            .collect(),
    ))
}

async fn update_config(
    State(state): State<FrontendState>,
    Json(update): Json<ConfigUpdate>,
) -> ApiResult<Json<ConfigResponse>> {
    let renderer_name = validate_friendly_name(&update.renderer_name)
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, error.to_string()))?;
    if update.renderer_port == 0 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "The renderer port must be between 1 and 65535.".to_owned(),
        ));
    }
    if !audio::available_backends().contains(&update.backend) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!(
                "The {} audio backend is not available in this build.",
                update.backend.config_name()
            ),
        ));
    }

    if let Some(device_name) = &update.output_device {
        let devices = devices_for_backend(update.backend).await?;
        if !devices.iter().any(|device| &device.name == device_name) {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                format!("Output device {device_name:?} was not found."),
            ));
        }
    }

    let mut config = state.config.lock().await;
    let mut updated = config.clone();
    updated.friendly_name = renderer_name.clone();
    updated.http_port = update.renderer_port;
    updated.audio.backend = update.backend;
    updated.audio.output_device = update.output_device;
    // ASIO, ALSA and CoreAudio cannot be switched to shared mode.
    updated.audio.exclusive = update.exclusive || update.backend != AudioBackend::Wasapi;
    // DoP cannot pass the Windows mixer, so shared WASAPI saves it off.
    updated.audio.dop = update.dop && !updated.audio.is_wasapi_shared();
    updated.save(&state.config_path).map_err(|error| {
        tracing::error!(%error, "could not save settings from the web interface");
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the configuration file.".to_owned(),
        )
    })?;
    *config = updated;

    state
        .renderer
        .set_friendly_name(&renderer_name)
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, error.to_string()))?;

    Ok(Json(config_response(
        &config,
        &state.config_path,
        state.service.as_deref(),
    )))
}

async fn devices_for_backend(backend: AudioBackend) -> ApiResult<Vec<DeviceInfo>> {
    if !audio::available_backends().contains(&backend) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!(
                "The {} audio backend is not available in this build.",
                backend.config_name()
            ),
        ));
    }

    tokio::task::spawn_blocking(move || audio::list_devices(backend))
        .await
        .map_err(|error| {
            tracing::error!(%error, "audio device listing task failed");
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not list output devices.".to_owned(),
            )
        })?
        .map_err(|error| {
            tracing::error!(%error, "could not list audio output devices");
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not list output devices.".to_owned(),
            )
        })
}

fn api_error(status: StatusCode, message: String) -> (StatusCode, Json<ApiError>) {
    (status, Json(ApiError { error: message }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{Json, extract::State};
    use tokio::sync::{Mutex, watch};

    use super::{
        ExitRequest, FrontendState, INDEX_HTML, NowPlayingResponse, device_response,
        now_playing_response, shutdown, update_config,
    };
    use crate::{
        audio::{DeviceInfo, PlayerHandle},
        config::{AudioBackend, Config},
        renderer::Renderer,
        service::SystemdService,
        upnp::OpenHomePlaylist,
    };

    async fn save(update: serde_json::Value) -> (super::ConfigResponse, Config) {
        let path = std::env::temp_dir().join(format!("renderer-{}.toml", uuid::Uuid::new_v4()));
        let renderer = Arc::new(Renderer::new(
            "test".to_owned(),
            "Test".to_owned(),
            PlayerHandle::detached(),
        ));
        let state = FrontendState {
            playlist: OpenHomePlaylist::new(Arc::clone(&renderer)),
            instance: "test".into(),
            renderer,
            config: Arc::new(Mutex::new(Config::default())),
            config_path: path.clone(),
            exit: watch::channel(None).0,
            service: None,
        };
        let response =
            update_config(State(state), Json(serde_json::from_value(update).unwrap())).await;
        let saved = Config::load_or_create(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let Ok(Json(response)) = response else {
            panic!("saving failed");
        };
        (response, saved)
    }

    // Devices are only listed for backends built in, so WASAPI is tested on
    // Windows only.
    #[cfg(windows)]
    #[tokio::test]
    async fn wasapi_shared_mode_is_saved_with_dop_off() {
        let (response, saved) = save(serde_json::json!({
            "renderer_name": "Test",
            "renderer_port": 49494,
            "backend": "wasapi",
            "output_device": null,
            "dop": true,
            "exclusive": false,
        }))
        .await;
        assert!(!saved.audio.exclusive);
        assert!(!saved.audio.dop);
        assert!(!response.exclusive);
        assert!(!response.dop_enabled);
    }

    #[test]
    fn only_alsa_devices_are_labelled_exclusive_or_shared() {
        let label = |backend, name: &str| {
            let device = DeviceInfo {
                name: name.to_owned(),
                is_default: false,
                bit_perfect_formats: None,
            };
            device_response(backend, device).access
        };
        assert_eq!(label(AudioBackend::Alsa, "hw:0,0"), Some("Exclusive"));
        assert_eq!(label(AudioBackend::Alsa, "default"), Some("Shared"));
        assert_eq!(label(AudioBackend::Wasapi, "Speakers"), None);
    }

    // The empty value means "System default", so `required` would make the
    // browser silently refuse to save it.
    #[test]
    fn the_system_default_output_device_can_be_saved() {
        let select = INDEX_HTML
            .split("<select id=\"output-device\"")
            .nth(1)
            .and_then(|rest| rest.split('>').next())
            .expect("the settings page has an output device list");
        assert!(!select.contains("required"));
    }

    #[tokio::test]
    async fn saving_from_the_web_page_stores_the_dop_switch() {
        let path = std::env::temp_dir().join(format!("renderer-{}.toml", uuid::Uuid::new_v4()));
        let renderer = Arc::new(Renderer::new(
            "test".to_owned(),
            "Test".to_owned(),
            PlayerHandle::detached(),
        ));
        let state = FrontendState {
            playlist: OpenHomePlaylist::new(Arc::clone(&renderer)),
            instance: "test".into(),
            renderer,
            config: Arc::new(Mutex::new(Config::default())),
            config_path: path.clone(),
            exit: watch::channel(None).0,
            service: None,
        };
        let update = serde_json::from_value(serde_json::json!({
            "renderer_name": "Test",
            "renderer_port": 49494,
            "backend": Config::default().audio.backend,
            "output_device": null,
            "dop": true,
        }))
        .unwrap();

        let response = update_config(State(state), Json(update)).await;
        let saved = Config::load_or_create(&path).unwrap();
        std::fs::remove_file(&path).unwrap();

        let Ok(Json(response)) = response else {
            panic!("saving failed");
        };
        assert!(response.dop);
        assert!(saved.audio.dop);
        assert_eq!(response.config_path, path.display().to_string());
    }

    fn shutdown_state(service: Option<SystemdService>) -> FrontendState {
        let renderer = Arc::new(Renderer::new(
            "test".to_owned(),
            "Test".to_owned(),
            PlayerHandle::detached(),
        ));
        FrontendState {
            playlist: OpenHomePlaylist::new(Arc::clone(&renderer)),
            instance: "test".into(),
            renderer,
            config: Arc::new(Mutex::new(Config::default())),
            config_path: std::env::temp_dir().join("unused-renderer.toml"),
            exit: watch::channel(None).0,
            service: service.map(Arc::new),
        }
    }

    #[tokio::test]
    async fn shutdown_is_refused_when_running_as_a_service() {
        let state = shutdown_state(Some(SystemdService {
            unit: "dlna-music-renderer.service".to_owned(),
            user: false,
        }));
        let exit = state.exit.subscribe();

        let Err((status, Json(error))) = shutdown(State(state.clone())).await else {
            panic!("shutdown was accepted");
        };
        assert_eq!(status, axum::http::StatusCode::CONFLICT);
        assert!(error.error.contains("sudo systemctl stop dlna-music-renderer.service"));

        // request_exit waits 500 ms before signalling.
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        assert_eq!(*exit.borrow(), None, "no exit was requested");
    }

    #[tokio::test]
    async fn shutdown_works_when_started_by_hand() {
        let state = shutdown_state(None);
        let exit = state.exit.subscribe();

        assert!(shutdown(State(state.clone())).await.is_ok());
        // request_exit waits 500 ms before signalling.
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        assert_eq!(*exit.borrow(), Some(ExitRequest::Shutdown));
    }

    const DIDL: &str = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/"><item id="1" parentID="0" restricted="1"><dc:title>So What</dc:title><upnp:artist>Miles Davis</upnp:artist><res protocolInfo="http-get:*:audio/flac:*" duration="0:09:22.000">http://media/so-what.flac</res></item></DIDL-Lite>"#;

    #[test]
    fn now_playing_shows_artist_title_and_duration() {
        let renderer = Renderer::new(
            "test".to_owned(),
            "Test".to_owned(),
            PlayerHandle::detached(),
        );
        assert_eq!(
            now_playing_response(&renderer.snapshot(), renderer.controller()),
            NowPlayingResponse {
                state: "idle",
                title: None,
                artist: None,
                duration_seconds: None,
                position_seconds: 0,
                format: None,
                error: None,
                protocol: None,
            }
        );

        renderer
            .set_uri("http://media/so-what.flac".to_owned(), DIDL.to_owned())
            .unwrap();
        renderer.play().unwrap();
        // The first track set is session 1.
        renderer.report_format(1, "FLAC 16-bit 44.1 kHz".to_owned());
        assert_eq!(
            now_playing_response(&renderer.snapshot(), renderer.controller()),
            NowPlayingResponse {
                state: "playing",
                title: Some("So What".to_owned()),
                artist: Some("Miles Davis".to_owned()),
                duration_seconds: Some(562),
                position_seconds: 0,
                format: Some("FLAC 16-bit 44.1 kHz".to_owned()),
                error: None,
                protocol: None,
            }
        );
    }

    #[test]
    fn now_playing_shows_why_a_track_failed_until_play_is_pressed_again() {
        let renderer = Renderer::new(
            "test".to_owned(),
            "Test".to_owned(),
            PlayerHandle::detached(),
        );
        renderer
            .set_uri("http://media/so-what.dsf".to_owned(), String::new())
            .unwrap();
        renderer.play().unwrap();
        let reason = "Speakers accepts up to 192 kHz; this track needs 705.6 kHz (DSD256 over DoP)";
        renderer.report_failure(1, reason.to_owned());

        let response = now_playing_response(&renderer.snapshot(), renderer.controller());
        assert_eq!(response.state, "stopped");
        assert_eq!(response.error.as_deref(), Some(reason));

        renderer.play().unwrap();
        assert_eq!(
            now_playing_response(&renderer.snapshot(), renderer.controller()).error,
            None
        );
    }
}
