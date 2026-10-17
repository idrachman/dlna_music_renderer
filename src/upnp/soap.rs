//! SOAP envelopes for UPnP actions: parsing requests, building responses and faults.

use axum::{
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use quick_xml::{Reader, events::Event};

use super::Service;
use crate::xml;

/// A UPnP error code and description, returned as a SOAP fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpnpError {
    pub code: u16,
    pub description: &'static str,
}

impl UpnpError {
    const fn new(code: u16, description: &'static str) -> Self {
        Self { code, description }
    }

    pub const INVALID_ACTION: Self = Self::new(401, "Invalid Action");
    pub const INVALID_ARGS: Self = Self::new(402, "Invalid Args");
    // AVTransport
    pub const TRANSITION_NOT_AVAILABLE: Self = Self::new(701, "Transition not available");
    pub const NO_CONTENTS: Self = Self::new(702, "No contents");
    pub const SEEK_MODE_NOT_SUPPORTED: Self = Self::new(710, "Seek mode not supported");
    pub const ILLEGAL_SEEK_TARGET: Self = Self::new(711, "Illegal seek target");
    pub const ILLEGAL_MIME_TYPE: Self = Self::new(714, "Illegal MIME-type");
    pub const INVALID_INSTANCE_ID: Self = Self::new(718, "Invalid InstanceID");
    // RenderingControl
    pub const INVALID_PRESET_NAME: Self = Self::new(701, "Invalid Name");
    // ConnectionManager
    pub const INVALID_CONNECTION: Self = Self::new(706, "Invalid connection reference");
}

/// A parsed action invocation.
#[derive(Debug, Default)]
pub struct Request {
    pub action: String,
    /// Namespace of the action element, e.g. the AVTransport service URN.
    pub service_type: String,
    args: Vec<(String, String)>,
}

impl Request {
    pub fn parse(body: &str) -> Result<Self, UpnpError> {
        let mut reader = Reader::from_str(body);
        let mut request = Request::default();
        let mut in_body = false;
        let mut depth_in_body = 0usize;
        let mut current_arg: Option<String> = None;
        let mut text = String::new();

        loop {
            let event = reader.read_event().map_err(|_| UpnpError::INVALID_ARGS)?;
            match event {
                Event::Start(start) if in_body => {
                    depth_in_body += 1;
                    let local = start.local_name().as_ref().to_owned();
                    if depth_in_body == 1 {
                        request.action = local;
                        request.service_type = namespace_of(&start);
                    } else if depth_in_body == 2 {
                        current_arg = Some(local);
                        text.clear();
                    }
                }
                // Self-closing: an action with no arguments, or an empty argument.
                Event::Empty(start) if in_body => {
                    let local = start.local_name().as_ref().to_owned();
                    if depth_in_body == 0 {
                        request.action = local;
                        request.service_type = namespace_of(&start);
                    } else if depth_in_body == 1 {
                        request.args.push((local, String::new()));
                    }
                }
                Event::Start(start) if start.local_name().as_ref() == "Body" => {
                    in_body = true;
                }
                Event::Text(t) if current_arg.is_some() => xml::push_text(&mut text, &t),
                Event::GeneralRef(r) if current_arg.is_some() => xml::push_reference(&mut text, &r),
                Event::CData(c) if current_arg.is_some() => {
                    text.push_str(&c.xml_content(quick_xml::XmlVersion::Implicit1_0))
                }
                Event::End(_) if in_body => {
                    if depth_in_body == 0 {
                        // </s:Body>
                        break;
                    }
                    if depth_in_body == 2
                        && let Some(name) = current_arg.take()
                    {
                        request.args.push((name, std::mem::take(&mut text)));
                    }
                    depth_in_body -= 1;
                }
                Event::Eof => break,
                _ => {}
            }
        }

        if request.action.is_empty() {
            return Err(UpnpError::INVALID_ACTION);
        }
        Ok(request)
    }

    pub fn arg(&self, name: &str) -> Result<&str, UpnpError> {
        self.args
            .iter()
            .find(|(arg, _)| arg == name)
            .map(|(_, value)| value.as_str())
            .ok_or(UpnpError::INVALID_ARGS)
    }

    /// Checks `InstanceID` is 0, the only instance this renderer has.
    pub fn require_instance_zero(&self) -> Result<(), UpnpError> {
        match self.arg("InstanceID")?.trim().parse::<u32>() {
            Ok(0) => Ok(()),
            Ok(_) => Err(UpnpError::INVALID_INSTANCE_ID),
            Err(_) => Err(UpnpError::INVALID_ARGS),
        }
    }
}

/// Returns the namespace URI bound to the element's prefix, if declared on it.
fn namespace_of(start: &quick_xml::events::BytesStart<'_>) -> String {
    let wanted = match start.name().prefix() {
        Some(prefix) => format!("xmlns:{}", prefix.as_ref()),
        None => "xmlns".to_owned(),
    };
    start
        .attributes()
        .flatten()
        .find(|attribute| attribute.key.as_ref() == wanted)
        .and_then(|attribute| xml::attribute_value(&attribute))
        .unwrap_or_default()
}

/// Parses a UPnP boolean (`0`/`1`, `true`/`false`, `yes`/`no`).
pub fn parse_bool(value: &str) -> Result<bool, UpnpError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Ok(true),
        "0" | "false" | "no" => Ok(false),
        _ => Err(UpnpError::INVALID_ARGS),
    }
}

fn xml_response(status: StatusCode, body: String) -> Response {
    (
        status,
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

pub fn response(service: Service, action: &str, outputs: &[(&str, String)]) -> Response {
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body>"#,
    );
    body.push_str(&format!(
        "<u:{action}Response xmlns:u=\"{}\">",
        service.urn()
    ));
    for (name, value) in outputs {
        body.push_str(&format!("<{name}>{}</{name}>", xml::escape(value)));
    }
    body.push_str(&format!("</u:{action}Response></s:Body></s:Envelope>"));
    xml_response(StatusCode::OK, body)
}

pub fn fault(error: UpnpError) -> Response {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body><s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail><UPnPError xmlns="urn:schemas-upnp-org:control-1-0"><errorCode>{}</errorCode><errorDescription>{}</errorDescription></UPnPError></detail></s:Fault></s:Body></s:Envelope>"#,
        error.code, error.description
    );
    xml_response(StatusCode::INTERNAL_SERVER_ERROR, body)
}

#[cfg(test)]
mod tests {
    use super::{Request, UpnpError, parse_bool};

    #[test]
    fn parses_action_namespace_and_escaped_arguments() {
        let body = r#"<?xml version="1.0"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
  <s:Body>
    <u:SetAVTransportURI xmlns:u="urn:schemas-upnp-org:service:AVTransport:1">
      <InstanceID>0</InstanceID>
      <CurrentURI>http://server/a.flac?x=1&amp;y=2</CurrentURI>
      <CurrentURIMetaData>&lt;DIDL-Lite&gt;&lt;/DIDL-Lite&gt;</CurrentURIMetaData>
      <Empty/>
    </u:SetAVTransportURI>
  </s:Body>
</s:Envelope>"#;
        let request = Request::parse(body).unwrap();
        assert_eq!(request.action, "SetAVTransportURI");
        assert_eq!(
            request.service_type,
            "urn:schemas-upnp-org:service:AVTransport:1"
        );
        assert_eq!(
            request.arg("CurrentURI"),
            Ok("http://server/a.flac?x=1&y=2")
        );
        assert_eq!(
            request.arg("CurrentURIMetaData"),
            Ok("<DIDL-Lite></DIDL-Lite>")
        );
        assert_eq!(request.arg("Empty"), Ok(""));
        assert_eq!(request.arg("Missing"), Err(UpnpError::INVALID_ARGS));
        assert_eq!(request.require_instance_zero(), Ok(()));
    }

    #[test]
    fn parses_self_closing_action() {
        let body = r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><u:ListPresets xmlns:u="urn:schemas-upnp-org:service:RenderingControl:1"/></s:Body></s:Envelope>"#;
        assert_eq!(Request::parse(body).unwrap().action, "ListPresets");
    }

    #[test]
    fn rejects_bodies_without_an_action() {
        assert!(Request::parse("<a/>").is_err());
        assert!(Request::parse("").is_err());
    }

    #[test]
    fn upnp_booleans() {
        assert_eq!(parse_bool("1"), Ok(true));
        assert_eq!(parse_bool("False"), Ok(false));
        assert!(parse_bool("maybe").is_err());
    }
}
