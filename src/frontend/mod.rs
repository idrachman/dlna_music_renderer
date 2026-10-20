use std::{path::PathBuf, sync::Arc};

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
    config::{AudioBackend, Config, DEFAULT_HTTP_PORT},
    renderer::{Renderer, validate_friendly_name},
};

const INDEX_HTML: &str = include_str!("index.html");
const STYLES_CSS: &str = include_str!("styles.css");
const APP_JS: &str = include_str!("app.js");

#[derive(Clone)]
struct FrontendState {
    renderer: Arc<Renderer>,
    config: Arc<Mutex<Config>>,
    config_path: PathBuf,
    restart: watch::Sender<bool>,
}

#[derive(Serialize)]
struct ConfigResponse {
    renderer_name: String,
    renderer_port: u16,
    default_port: u16,
    backend: String,
    output_device: Option<String>,
    available_backends: Vec<String>,
}

#[derive(Deserialize)]
struct ConfigUpdate {
    renderer_name: String,
    renderer_port: u16,
    backend: AudioBackend,
    output_device: Option<String>,
}

#[derive(Deserialize)]
struct DeviceQuery {
    backend: AudioBackend,
}

#[derive(Serialize)]
struct DeviceResponse {
    name: String,
    is_default: bool,
}

#[derive(Serialize)]
struct ApiError {
    error: String,
}

type ApiResult<T> = Result<T, (StatusCode, Json<ApiError>)>;

pub fn router(
    renderer: Arc<Renderer>,
    config: Arc<Mutex<Config>>,
    config_path: PathBuf,
    restart_tx: watch::Sender<bool>,
) -> Router {
    let state = FrontendState {
        renderer,
        config,
        config_path,
        restart: restart_tx,
    };

    Router::new()
        .route("/", get(index))
        .route("/assets/styles.css", get(styles))
        .route("/assets/app.js", get(script))
        .route("/api/config", get(get_config).put(update_config))
        .route("/api/devices", get(get_devices))
        .route("/api/restart", post(restart))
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

async fn get_config(State(state): State<FrontendState>) -> Json<ConfigResponse> {
    let config = state.config.lock().await;
    Json(ConfigResponse {
        renderer_name: config.friendly_name.clone(),
        renderer_port: config.http_port,
        default_port: DEFAULT_HTTP_PORT,
        backend: config.audio.backend.config_name().to_owned(),
        output_device: config.audio.output_device.clone(),
        available_backends: audio::available_backends()
            .into_iter()
            .map(|backend| backend.config_name().to_owned())
            .collect(),
    })
}

async fn restart(State(state): State<FrontendState>) -> ApiResult<Json<serde_json::Value>> {
    let restart = state.restart.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if let Err(error) = restart.send(true) {
            tracing::error!(%error, "could not request application restart");
        }
    });
    Ok(Json(serde_json::json!({
        "message": "Renderer is restarting."
    })))
}

async fn get_devices(Query(query): Query<DeviceQuery>) -> ApiResult<Json<Vec<DeviceResponse>>> {
    let devices = devices_for_backend(query.backend).await?;
    Ok(Json(
        devices
            .into_iter()
            .map(|device| DeviceResponse {
                name: device.name,
                is_default: device.is_default,
            })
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

    Ok(Json(ConfigResponse {
        renderer_name,
        renderer_port: config.http_port,
        default_port: DEFAULT_HTTP_PORT,
        backend: config.audio.backend.config_name().to_owned(),
        output_device: config.audio.output_device.clone(),
        available_backends: audio::available_backends()
            .into_iter()
            .map(|backend| backend.config_name().to_owned())
            .collect(),
    }))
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
