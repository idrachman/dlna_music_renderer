//! The UPnP device: description documents, SOAP control and GENA eventing.

mod av_transport;
mod connection_manager;
mod description;
mod eventing;
mod rendering_control;
mod soap;

use std::sync::Arc;

use axum::{
    Router,
    extract::State,
    http::{HeaderMap, Method},
    response::Response,
    routing::{any, get, post},
};

pub use eventing::EventHub;

use crate::renderer::Renderer;

pub const DEVICE_TYPE: &str = "urn:schemas-upnp-org:device:MediaRenderer:1";
pub const DESCRIPTION_PATH: &str = "/description.xml";

/// Value for the `SERVER` header in SSDP and HTTP responses.
pub fn server_header() -> String {
    format!(
        "{}/1.0 UPnP/1.0 DLNADOC/1.50 {}/{}",
        std::env::consts::OS,
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION")
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Service {
    AvTransport,
    RenderingControl,
    ConnectionManager,
}

impl Service {
    pub const ALL: [Service; 3] = [
        Service::AvTransport,
        Service::RenderingControl,
        Service::ConnectionManager,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::AvTransport => "AVTransport",
            Self::RenderingControl => "RenderingControl",
            Self::ConnectionManager => "ConnectionManager",
        }
    }

    pub fn urn(self) -> &'static str {
        match self {
            Self::AvTransport => "urn:schemas-upnp-org:service:AVTransport:1",
            Self::RenderingControl => "urn:schemas-upnp-org:service:RenderingControl:1",
            Self::ConnectionManager => "urn:schemas-upnp-org:service:ConnectionManager:1",
        }
    }

    fn service_id(self) -> String {
        format!("urn:upnp-org:serviceId:{}", self.name())
    }

    fn scpd_path(self) -> String {
        format!("/{}/scpd.xml", self.name())
    }

    fn control_path(self) -> String {
        format!("/{}/control", self.name())
    }

    fn event_path(self) -> String {
        format!("/{}/event", self.name())
    }
}

#[derive(Clone)]
pub struct AppState {
    pub renderer: Arc<Renderer>,
    pub events: Arc<EventHub>,
}

pub fn router(renderer: Arc<Renderer>, events: Arc<EventHub>) -> Router {
    let mut router = Router::new().route(DESCRIPTION_PATH, get(description::device_description));

    for service in Service::ALL {
        router = router
            .route(
                &service.scpd_path(),
                get(move || async move { description::service_description(service) }),
            )
            .route(
                &service.control_path(),
                post(move |State(state): State<AppState>, body: String| async move {
                    control(service, &state, &body)
                }),
            )
            // SUBSCRIBE and UNSUBSCRIBE are not standard HTTP methods, so the
            // handler matches on the method itself.
            .route(
                &service.event_path(),
                any(
                    move |State(state): State<AppState>, method: Method, headers: HeaderMap| async move {
                        eventing::handle(service, &state, &method, &headers)
                    },
                ),
            );
    }

    router.with_state(AppState { renderer, events })
}

fn control(service: Service, state: &AppState, body: &str) -> Response {
    let request = match soap::Request::parse(body) {
        Ok(request) => request,
        Err(error) => return soap::fault(error),
    };
    if !request.service_type.is_empty() && request.service_type != service.urn() {
        return soap::fault(soap::UpnpError::INVALID_ACTION);
    }

    let result = match service {
        Service::AvTransport => av_transport::invoke(&state.renderer, &request),
        Service::RenderingControl => rendering_control::invoke(&state.renderer, &request),
        Service::ConnectionManager => connection_manager::invoke(&state.renderer, &request),
    };
    match result {
        Ok(outputs) => soap::response(service, &request.action, &outputs),
        Err(error) => {
            tracing::debug!(action = %request.action, code = error.code, "UPnP action failed");
            soap::fault(error)
        }
    }
}
