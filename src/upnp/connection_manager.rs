//! ConnectionManager:1 — advertises which formats the renderer can play.

use super::{
    description::{ActionSpec, Direction::*, StateVariable as Var},
    soap::{Request, UpnpError},
};
use crate::{didl::SUPPORTED_MIME_TYPES, renderer::Renderer};

/// The single, implicit connection every renderer without
/// PrepareForConnection exposes.
const CONNECTION_ID: &str = "0";

pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        name: "GetProtocolInfo",
        args: &[
            ("Source", Out, "SourceProtocolInfo"),
            ("Sink", Out, "SinkProtocolInfo"),
        ],
    },
    ActionSpec {
        name: "GetCurrentConnectionIDs",
        args: &[("ConnectionIDs", Out, "CurrentConnectionIDs")],
    },
    ActionSpec {
        name: "GetCurrentConnectionInfo",
        args: &[
            ("ConnectionID", In, "A_ARG_TYPE_ConnectionID"),
            ("RcsID", Out, "A_ARG_TYPE_RcsID"),
            ("AVTransportID", Out, "A_ARG_TYPE_AVTransportID"),
            ("ProtocolInfo", Out, "A_ARG_TYPE_ProtocolInfo"),
            ("PeerConnectionManager", Out, "A_ARG_TYPE_ConnectionManager"),
            ("PeerConnectionID", Out, "A_ARG_TYPE_ConnectionID"),
            ("Direction", Out, "A_ARG_TYPE_Direction"),
            ("Status", Out, "A_ARG_TYPE_ConnectionStatus"),
        ],
    },
];

pub const STATE_VARIABLES: &[Var] = &[
    Var::new("SourceProtocolInfo", "string").evented(),
    Var::new("SinkProtocolInfo", "string").evented(),
    Var::new("CurrentConnectionIDs", "string").evented(),
    Var::new("A_ARG_TYPE_ConnectionStatus", "string").allowed(&[
        "OK",
        "ContentFormatMismatch",
        "InsufficientBandwidth",
        "UnreliableChannel",
        "Unknown",
    ]),
    Var::new("A_ARG_TYPE_ConnectionManager", "string"),
    Var::new("A_ARG_TYPE_Direction", "string").allowed(&["Input", "Output"]),
    Var::new("A_ARG_TYPE_ProtocolInfo", "string"),
    Var::new("A_ARG_TYPE_ConnectionID", "i4"),
    Var::new("A_ARG_TYPE_AVTransportID", "i4"),
    Var::new("A_ARG_TYPE_RcsID", "i4"),
];

/// e.g. `http-get:*:audio/flac:*,http-get:*:audio/x-flac:*,...`
pub fn sink_protocol_info() -> String {
    SUPPORTED_MIME_TYPES
        .iter()
        .map(|mime| format!("http-get:*:{mime}:*"))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn invoke(
    renderer: &Renderer,
    request: &Request,
) -> Result<Vec<(&'static str, String)>, UpnpError> {
    match request.action.as_str() {
        "GetProtocolInfo" => Ok(vec![
            ("Source", String::new()),
            ("Sink", sink_protocol_info()),
        ]),
        "GetCurrentConnectionIDs" => Ok(vec![("ConnectionIDs", CONNECTION_ID.to_owned())]),
        "GetCurrentConnectionInfo" => {
            if request.arg("ConnectionID")?.trim() != CONNECTION_ID {
                return Err(UpnpError::INVALID_CONNECTION);
            }
            let protocol_info = renderer
                .snapshot()
                .protocol_info()
                .unwrap_or_default()
                .to_owned();
            Ok(vec![
                ("RcsID", "0".to_owned()),
                ("AVTransportID", "0".to_owned()),
                ("ProtocolInfo", protocol_info),
                ("PeerConnectionManager", String::new()),
                ("PeerConnectionID", "-1".to_owned()),
                ("Direction", "Input".to_owned()),
                ("Status", "OK".to_owned()),
            ])
        }
        _ => Err(UpnpError::INVALID_ACTION),
    }
}

/// ConnectionManager events its variables directly rather than via LastChange.
pub fn evented_properties() -> Vec<(&'static str, String)> {
    vec![
        ("SourceProtocolInfo", String::new()),
        ("SinkProtocolInfo", sink_protocol_info()),
        ("CurrentConnectionIDs", CONNECTION_ID.to_owned()),
    ]
}
