//! The UPnP device: description documents, SOAP control and GENA eventing.

mod av_transport;
mod connection_manager;
mod description;
mod eventing;
mod openhome_playlist;
mod openhome_product;
mod openhome_time;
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
pub use openhome_playlist::OpenHomePlaylist;
#[cfg(test)]
pub use openhome_playlist::{PlaylistSnapshot, PlaylistTrack};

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
    OpenHomePlaylist,
    OpenHomeProduct,
    OpenHomeTime,
}

impl Service {
    pub const ALL: [Service; 6] = [
        Service::AvTransport,
        Service::RenderingControl,
        Service::ConnectionManager,
        Service::OpenHomeProduct,
        Service::OpenHomePlaylist,
        Service::OpenHomeTime,
    ];

    pub fn is_openhome(self) -> bool {
        matches!(
            self,
            Self::OpenHomePlaylist | Self::OpenHomeProduct | Self::OpenHomeTime
        )
    }

    fn name(self) -> &'static str {
        match self {
            Self::AvTransport => "AVTransport",
            Self::RenderingControl => "RenderingControl",
            Self::ConnectionManager => "ConnectionManager",
            Self::OpenHomePlaylist => "OpenHome/Playlist",
            Self::OpenHomeProduct => "OpenHome/Product",
            Self::OpenHomeTime => "OpenHome/Time",
        }
    }

    pub fn urn(self) -> &'static str {
        match self {
            Self::AvTransport => "urn:schemas-upnp-org:service:AVTransport:1",
            Self::RenderingControl => "urn:schemas-upnp-org:service:RenderingControl:1",
            Self::ConnectionManager => "urn:schemas-upnp-org:service:ConnectionManager:1",
            Self::OpenHomePlaylist => "urn:av-openhome-org:service:Playlist:1",
            Self::OpenHomeProduct => "urn:av-openhome-org:service:Product:1",
            Self::OpenHomeTime => "urn:av-openhome-org:service:Time:1",
        }
    }

    fn service_id(self) -> String {
        match self {
            Self::OpenHomePlaylist => "urn:av-openhome-org:serviceId:Playlist".to_owned(),
            Self::OpenHomeProduct => "urn:av-openhome-org:serviceId:Product".to_owned(),
            Self::OpenHomeTime => "urn:av-openhome-org:serviceId:Time".to_owned(),
            _ => format!("urn:upnp-org:serviceId:{}", self.name()),
        }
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
    pub openhome_playlist: Arc<OpenHomePlaylist>,
}

pub fn router(
    renderer: Arc<Renderer>,
    events: Arc<EventHub>,
    openhome_playlist: Arc<OpenHomePlaylist>,
) -> Router {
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

    router.with_state(AppState {
        renderer,
        events,
        openhome_playlist,
    })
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
        Service::RenderingControl => rendering_control::invoke(&request),
        Service::ConnectionManager => connection_manager::invoke(&state.renderer, &request),
        Service::OpenHomePlaylist => state.openhome_playlist.invoke(&request),
        Service::OpenHomeProduct => openhome_product::invoke(&state.renderer, &request),
        Service::OpenHomeTime => openhome_time::invoke(&state.renderer.snapshot(), &request),
    };
    match result {
        Ok(outputs) => soap::response(service, &request.action, &outputs),
        Err(error) => {
            // A refusal of a playback command is why a track does not play or
            // the control point does not move on, so it is worth a warning.
            let playback_service = matches!(
                service,
                Service::AvTransport | Service::OpenHomePlaylist
            );
            if playback_service && matches!(error.code, 701 | 702 | 710 | 711 | 714 | 801) {
                tracing::warn!(
                    action = %request.action,
                    code = error.code,
                    reason = error.description,
                    "the renderer refused a playback command from the control point"
                );
            } else {
                tracing::debug!(action = %request.action, code = error.code, "UPnP action failed");
            }
            soap::fault(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Service;

    #[test]
    fn openhome_services_are_registered_for_discovery_and_control() {
        assert!(Service::ALL.contains(&Service::OpenHomeProduct));
        assert!(Service::ALL.contains(&Service::OpenHomePlaylist));
        assert!(Service::ALL.contains(&Service::OpenHomeTime));
        assert_eq!(
            Service::OpenHomeTime.urn(),
            "urn:av-openhome-org:service:Time:1"
        );
        assert_eq!(Service::OpenHomeTime.scpd_path(), "/OpenHome/Time/scpd.xml");
        assert_eq!(
            Service::OpenHomeTime.control_path(),
            "/OpenHome/Time/control"
        );
        assert_eq!(Service::OpenHomeTime.event_path(), "/OpenHome/Time/event");
        assert_eq!(
            Service::OpenHomeProduct.urn(),
            "urn:av-openhome-org:service:Product:1"
        );
        assert_eq!(
            Service::OpenHomePlaylist.urn(),
            "urn:av-openhome-org:service:Playlist:1"
        );
        assert_eq!(
            Service::OpenHomePlaylist.control_path(),
            "/OpenHome/Playlist/control"
        );
        assert_eq!(
            Service::OpenHomePlaylist.event_path(),
            "/OpenHome/Playlist/event"
        );
    }
}
