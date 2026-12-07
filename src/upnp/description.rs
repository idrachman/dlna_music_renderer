//! The device description (`description.xml`) and each service's SCPD.

use std::fmt::Write;

use axum::{
    extract::State,
    http::header,
    response::{IntoResponse, Response},
};

use super::{
    AppState, DEVICE_TYPE, Service, av_transport, connection_manager, openhome_playlist,
    openhome_product, openhome_time, rendering_control,
};
use crate::xml;

#[derive(Clone, Copy)]
pub enum Direction {
    In,
    Out,
}

/// An action as listed in a service's SCPD: its name and
/// `(argument, direction, relatedStateVariable)` triples.
pub struct ActionSpec {
    pub name: &'static str,
    pub args: &'static [(&'static str, Direction, &'static str)],
}

pub struct StateVariable {
    pub name: &'static str,
    pub data_type: &'static str,
    pub evented: bool,
    pub allowed: &'static [&'static str],
    pub range: Option<(i64, i64, i64)>,
}

impl StateVariable {
    pub const fn new(name: &'static str, data_type: &'static str) -> Self {
        Self {
            name,
            data_type,
            evented: false,
            allowed: &[],
            range: None,
        }
    }

    pub const fn evented(self) -> Self {
        Self {
            evented: true,
            ..self
        }
    }

    pub const fn allowed(self, allowed: &'static [&'static str]) -> Self {
        Self { allowed, ..self }
    }

    pub const fn range(self, min: i64, max: i64, step: i64) -> Self {
        Self {
            range: Some((min, max, step)),
            ..self
        }
    }
}

fn xml_response(body: String) -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                "text/xml; charset=\"utf-8\"".to_owned(),
            ),
            (header::SERVER, super::server_header()),
        ],
        body,
    )
        .into_response()
}

/// Built on every request so a renamed renderer is reflected immediately.
pub async fn device_description(State(state): State<AppState>) -> Response {
    let renderer = &state.renderer;
    let mut services = String::new();
    for service in Service::ALL {
        let _ = write!(
            services,
            "<service><serviceType>{}</serviceType><serviceId>{}</serviceId><SCPDURL>{}</SCPDURL><controlURL>{}</controlURL><eventSubURL>{}</eventSubURL></service>",
            service.urn(),
            service.service_id(),
            service.scpd_path(),
            service.control_path(),
            service.event_path(),
        );
    }

    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<root xmlns="urn:schemas-upnp-org:device-1-0" xmlns:dlna="urn:schemas-dlna-org:device-1-0">
<specVersion><major>1</major><minor>0</minor></specVersion>
<device>
<deviceType>{DEVICE_TYPE}</deviceType>
<dlna:X_DLNADOC>DMR-1.50</dlna:X_DLNADOC>
<friendlyName>{name}</friendlyName>
<manufacturer>IMD Technology Services, LLC</manufacturer>
<modelDescription>Most Symphonia-compatible network music renderer</modelDescription>
<modelName>dlna_music_renderer</modelName>
<modelNumber>{version}</modelNumber>
<UDN>uuid:{uuid}</UDN>
<serviceList>{services}</serviceList>
</device>
</root>"#,
        name = xml::escape(&renderer.friendly_name()),
        version = env!("CARGO_PKG_VERSION"),
        uuid = renderer.uuid,
    );
    xml_response(body)
}

pub fn service_description(service: Service) -> Response {
    let (actions, variables) = match service {
        Service::AvTransport => (av_transport::ACTIONS, av_transport::STATE_VARIABLES),
        Service::RenderingControl => (
            rendering_control::ACTIONS,
            rendering_control::STATE_VARIABLES,
        ),
        Service::ConnectionManager => (
            connection_manager::ACTIONS,
            connection_manager::STATE_VARIABLES,
        ),
        Service::OpenHomePlaylist => (
            openhome_playlist::ACTIONS,
            openhome_playlist::STATE_VARIABLES,
        ),
        Service::OpenHomeProduct => (openhome_product::ACTIONS, openhome_product::STATE_VARIABLES),
        Service::OpenHomeTime => (openhome_time::ACTIONS, openhome_time::STATE_VARIABLES),
    };
    let minor_version = if service.is_openhome() { 1 } else { 0 };
    xml_response(scpd(actions, variables, minor_version))
}

fn scpd(actions: &[ActionSpec], variables: &[StateVariable], minor_version: u8) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?>
<scpd xmlns="urn:schemas-upnp-org:service-1-0">
<specVersion><major>1</major><minor>"#,
    );
    let _ = write!(out, "{minor_version}</minor></specVersion>\n<actionList>");
    for action in actions {
        let _ = write!(out, "<action><name>{}</name><argumentList>", action.name);
        for (name, direction, related) in action.args {
            let direction = match direction {
                Direction::In => "in",
                Direction::Out => "out",
            };
            let _ = write!(
                out,
                "<argument><name>{name}</name><direction>{direction}</direction><relatedStateVariable>{related}</relatedStateVariable></argument>"
            );
        }
        out.push_str("</argumentList></action>");
    }
    out.push_str("</actionList>\n<serviceStateTable>");
    for variable in variables {
        let _ = write!(
            out,
            "<stateVariable sendEvents=\"{}\"><name>{}</name><dataType>{}</dataType>",
            if variable.evented { "yes" } else { "no" },
            variable.name,
            variable.data_type
        );
        if !variable.allowed.is_empty() {
            out.push_str("<allowedValueList>");
            for value in variable.allowed {
                let _ = write!(out, "<allowedValue>{value}</allowedValue>");
            }
            out.push_str("</allowedValueList>");
        }
        if let Some((min, max, step)) = variable.range {
            let _ = write!(
                out,
                "<allowedValueRange><minimum>{min}</minimum><maximum>{max}</maximum><step>{step}</step></allowedValueRange>"
            );
        }
        out.push_str("</stateVariable>");
    }
    out.push_str("</serviceStateTable>\n</scpd>");
    out
}

#[cfg(test)]
mod tests {
    use super::super::{
        av_transport, connection_manager, openhome_playlist, openhome_product, openhome_time,
        rendering_control,
    };
    use super::{ActionSpec, StateVariable, scpd};

    /// Every argument must point at a declared state variable, or strict
    /// control points will reject the whole service.
    fn assert_consistent(actions: &[ActionSpec], variables: &[StateVariable]) {
        for action in actions {
            for (arg, _, related) in action.args {
                assert!(
                    variables.iter().any(|v| v.name == *related),
                    "{}.{arg} refers to undeclared {related}",
                    action.name
                );
            }
        }
    }

    #[test]
    fn service_tables_are_consistent() {
        assert_consistent(av_transport::ACTIONS, av_transport::STATE_VARIABLES);
        assert_consistent(
            rendering_control::ACTIONS,
            rendering_control::STATE_VARIABLES,
        );
        assert_consistent(
            connection_manager::ACTIONS,
            connection_manager::STATE_VARIABLES,
        );
        assert_consistent(
            openhome_playlist::ACTIONS,
            openhome_playlist::STATE_VARIABLES,
        );
        assert_consistent(openhome_product::ACTIONS, openhome_product::STATE_VARIABLES);
        assert_consistent(openhome_time::ACTIONS, openhome_time::STATE_VARIABLES);
    }

    #[test]
    fn openhome_service_descriptions_include_required_actions_and_version() {
        let playlist = scpd(
            openhome_playlist::ACTIONS,
            openhome_playlist::STATE_VARIABLES,
            1,
        );
        assert!(playlist.contains("<minor>1</minor>"));
        assert!(playlist.contains("<name>Insert</name>"));
        assert!(playlist.contains("<name>IdArrayChanged</name>"));

        let product = scpd(
            openhome_product::ACTIONS,
            openhome_product::STATE_VARIABLES,
            1,
        );
        assert!(product.contains("<name>SourceXml</name>"));
    }
}
