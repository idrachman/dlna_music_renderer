//! OpenHome Time:1 — the playing track's position and length, and a count of
//! tracks started, all evented so control points can show progress without
//! polling.

use super::{
    description::{ActionSpec, Direction::*, StateVariable as Var},
    soap::{Request, UpnpError},
};
use crate::renderer::TransportSnapshot;

pub const ACTIONS: &[ActionSpec] = &[ActionSpec {
    name: "Time",
    args: &[
        ("TrackCount", Out, "TrackCount"),
        ("Duration", Out, "Duration"),
        ("Seconds", Out, "Seconds"),
    ],
}];

pub const STATE_VARIABLES: &[Var] = &[
    Var::new("TrackCount", "ui4").evented(),
    Var::new("Duration", "ui4").evented(),
    Var::new("Seconds", "ui4").evented(),
];

fn ui4(value: u64) -> String {
    value.min(u64::from(u32::MAX)).to_string()
}

pub fn invoke(
    snapshot: &TransportSnapshot,
    request: &Request,
) -> Result<Vec<(&'static str, String)>, UpnpError> {
    match request.action.as_str() {
        "Time" => Ok(evented_properties(snapshot)),
        _ => Err(UpnpError::INVALID_ACTION),
    }
}

/// The evented variables, in SCPD order. Also the `Time` action's outputs,
/// which share their names.
pub fn evented_properties(snapshot: &TransportSnapshot) -> Vec<(&'static str, String)> {
    vec![
        ("TrackCount", snapshot.track_count.to_string()),
        ("Duration", ui4(snapshot.duration_seconds().unwrap_or(0))),
        ("Seconds", ui4(snapshot.position_seconds)),
    ]
}

#[cfg(test)]
mod tests {
    use super::invoke;
    use crate::{audio::PlayerHandle, renderer::Renderer, upnp::soap::Request};

    fn request(action: &str) -> Request {
        Request::parse(&format!(
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><u:{action} xmlns:u="urn:av-openhome-org:service:Time:1"></u:{action}></s:Body></s:Envelope>"#
        ))
        .unwrap()
    }

    #[test]
    fn time_reports_track_count_duration_and_position() {
        let renderer = Renderer::new(
            "test".to_owned(),
            "Den".to_owned(),
            PlayerHandle::detached(),
        );
        assert_eq!(
            invoke(&renderer.snapshot(), &request("Time")).unwrap(),
            vec![
                ("TrackCount", "0".to_owned()),
                ("Duration", "0".to_owned()),
                ("Seconds", "0".to_owned()),
            ]
        );

        renderer
            .set_uri("http://host/a.flac".to_owned(), String::new())
            .unwrap();
        renderer.play().unwrap();
        renderer.report_duration(1, 240);
        renderer.report_position(1, 17);
        assert_eq!(
            invoke(&renderer.snapshot(), &request("Time")).unwrap(),
            vec![
                ("TrackCount", "1".to_owned()),
                ("Duration", "240".to_owned()),
                ("Seconds", "17".to_owned()),
            ]
        );
        assert_eq!(
            invoke(&renderer.snapshot(), &request("Bogus")).unwrap_err(),
            crate::upnp::soap::UpnpError::INVALID_ACTION
        );
    }
}
