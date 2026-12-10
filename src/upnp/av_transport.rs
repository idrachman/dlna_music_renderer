//! AVTransport:1 — what to play and the play/pause/stop/seek controls.

use super::{
    description::{ActionSpec, Direction::*, StateVariable as Var},
    eventing::EventVar,
    soap::{Request, UpnpError},
};
use crate::{
    didl::{format_hms, parse_hms},
    renderer::{ControlProtocol, Renderer, TransportError, TransportSnapshot, TransportState},
};

/// AbsoluteCounterPosition / RelativeCounterPosition value meaning "not implemented".
const COUNTER_NOT_IMPLEMENTED: &str = "2147483647";
const NOT_IMPLEMENTED: &str = "NOT_IMPLEMENTED";
const UNKNOWN_TIME: &str = "00:00:00";

const IID: (&str, super::description::Direction, &str) =
    ("InstanceID", In, "A_ARG_TYPE_InstanceID");

pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        name: "SetAVTransportURI",
        args: &[
            IID,
            ("CurrentURI", In, "AVTransportURI"),
            ("CurrentURIMetaData", In, "AVTransportURIMetaData"),
        ],
    },
    ActionSpec {
        name: "SetNextAVTransportURI",
        args: &[
            IID,
            ("NextURI", In, "NextAVTransportURI"),
            ("NextURIMetaData", In, "NextAVTransportURIMetaData"),
        ],
    },
    ActionSpec {
        name: "GetMediaInfo",
        args: &[
            IID,
            ("NrTracks", Out, "NumberOfTracks"),
            ("MediaDuration", Out, "CurrentMediaDuration"),
            ("CurrentURI", Out, "AVTransportURI"),
            ("CurrentURIMetaData", Out, "AVTransportURIMetaData"),
            ("NextURI", Out, "NextAVTransportURI"),
            ("NextURIMetaData", Out, "NextAVTransportURIMetaData"),
            ("PlayMedium", Out, "PlaybackStorageMedium"),
            ("RecordMedium", Out, "RecordStorageMedium"),
            ("WriteStatus", Out, "RecordMediumWriteStatus"),
        ],
    },
    ActionSpec {
        name: "GetTransportInfo",
        args: &[
            IID,
            ("CurrentTransportState", Out, "TransportState"),
            ("CurrentTransportStatus", Out, "TransportStatus"),
            ("CurrentSpeed", Out, "TransportPlaySpeed"),
        ],
    },
    ActionSpec {
        name: "GetPositionInfo",
        args: &[
            IID,
            ("Track", Out, "CurrentTrack"),
            ("TrackDuration", Out, "CurrentTrackDuration"),
            ("TrackMetaData", Out, "CurrentTrackMetaData"),
            ("TrackURI", Out, "CurrentTrackURI"),
            ("RelTime", Out, "RelativeTimePosition"),
            ("AbsTime", Out, "AbsoluteTimePosition"),
            ("RelCount", Out, "RelativeCounterPosition"),
            ("AbsCount", Out, "AbsoluteCounterPosition"),
        ],
    },
    ActionSpec {
        name: "GetDeviceCapabilities",
        args: &[
            IID,
            ("PlayMedia", Out, "PossiblePlaybackStorageMedia"),
            ("RecMedia", Out, "PossibleRecordStorageMedia"),
            ("RecQualityModes", Out, "PossibleRecordQualityModes"),
        ],
    },
    ActionSpec {
        name: "GetTransportSettings",
        args: &[
            IID,
            ("PlayMode", Out, "CurrentPlayMode"),
            ("RecQualityMode", Out, "CurrentRecordQualityMode"),
        ],
    },
    ActionSpec {
        name: "GetCurrentTransportActions",
        args: &[IID, ("Actions", Out, "CurrentTransportActions")],
    },
    ActionSpec {
        name: "Play",
        args: &[IID, ("Speed", In, "TransportPlaySpeed")],
    },
    ActionSpec {
        name: "Pause",
        args: &[IID],
    },
    ActionSpec {
        name: "Stop",
        args: &[IID],
    },
    ActionSpec {
        name: "Seek",
        args: &[
            IID,
            ("Unit", In, "A_ARG_TYPE_SeekMode"),
            ("Target", In, "A_ARG_TYPE_SeekTarget"),
        ],
    },
    ActionSpec {
        name: "Next",
        args: &[IID],
    },
    ActionSpec {
        name: "Previous",
        args: &[IID],
    },
];

pub const STATE_VARIABLES: &[Var] = &[
    Var::new("TransportState", "string").allowed(&[
        "STOPPED",
        "PLAYING",
        "PAUSED_PLAYBACK",
        "TRANSITIONING",
        "NO_MEDIA_PRESENT",
    ]),
    Var::new("TransportStatus", "string").allowed(&["OK", "ERROR_OCCURRED"]),
    Var::new("PlaybackStorageMedium", "string").allowed(&["NETWORK", "NONE"]),
    Var::new("RecordStorageMedium", "string").allowed(&[NOT_IMPLEMENTED]),
    Var::new("PossiblePlaybackStorageMedia", "string"),
    Var::new("PossibleRecordStorageMedia", "string"),
    Var::new("CurrentPlayMode", "string").allowed(&["NORMAL"]),
    Var::new("TransportPlaySpeed", "string").allowed(&["1"]),
    Var::new("RecordMediumWriteStatus", "string").allowed(&[NOT_IMPLEMENTED]),
    Var::new("CurrentRecordQualityMode", "string").allowed(&[NOT_IMPLEMENTED]),
    Var::new("PossibleRecordQualityModes", "string"),
    Var::new("NumberOfTracks", "ui4").range(0, 1, 1),
    Var::new("CurrentTrack", "ui4").range(0, 1, 1),
    Var::new("CurrentTrackDuration", "string"),
    Var::new("CurrentMediaDuration", "string"),
    Var::new("CurrentTrackMetaData", "string"),
    Var::new("CurrentTrackURI", "string"),
    Var::new("AVTransportURI", "string"),
    Var::new("AVTransportURIMetaData", "string"),
    Var::new("NextAVTransportURI", "string"),
    Var::new("NextAVTransportURIMetaData", "string"),
    Var::new("RelativeTimePosition", "string"),
    Var::new("AbsoluteTimePosition", "string"),
    Var::new("RelativeCounterPosition", "i4"),
    Var::new("AbsoluteCounterPosition", "i4"),
    Var::new("CurrentTransportActions", "string"),
    Var::new("LastChange", "string").evented(),
    Var::new("A_ARG_TYPE_SeekMode", "string").allowed(&["REL_TIME", "ABS_TIME", "TRACK_NR"]),
    Var::new("A_ARG_TYPE_SeekTarget", "string"),
    Var::new("A_ARG_TYPE_InstanceID", "ui4"),
];

impl From<TransportError> for UpnpError {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::NoMedia => UpnpError::NO_CONTENTS,
            TransportError::TransitionNotAvailable => UpnpError::TRANSITION_NOT_AVAILABLE,
            TransportError::UnsupportedFormat => UpnpError::ILLEGAL_MIME_TYPE,
            TransportError::DopNotSupported => UpnpError::DOP_NOT_SUPPORTED,
            TransportError::IllegalSeekTarget => UpnpError::ILLEGAL_SEEK_TARGET,
        }
    }
}

pub fn invoke(
    renderer: &Renderer,
    request: &Request,
) -> Result<Vec<(&'static str, String)>, UpnpError> {
    request.require_instance_zero()?;
    let result = dispatch(renderer, request);
    let drives_playback = matches!(
        request.action.as_str(),
        "SetAVTransportURI" | "SetNextAVTransportURI" | "Play" | "Pause" | "Stop" | "Seek"
    );
    if drives_playback && result.is_ok() {
        renderer.set_controller(ControlProtocol::UpnpAv);
    }
    result
}

fn dispatch(
    renderer: &Renderer,
    request: &Request,
) -> Result<Vec<(&'static str, String)>, UpnpError> {
    let none = Vec::new();

    match request.action.as_str() {
        "SetAVTransportURI" => {
            let uri = request.arg("CurrentURI")?.trim().to_owned();
            let metadata = request
                .arg("CurrentURIMetaData")
                .unwrap_or_default()
                .to_owned();
            renderer.set_uri(uri, metadata)?;
            Ok(none)
        }
        "SetNextAVTransportURI" => {
            let uri = request.arg("NextURI")?.trim().to_owned();
            let metadata = request
                .arg("NextURIMetaData")
                .unwrap_or_default()
                .to_owned();
            renderer.set_next_uri(uri, metadata)?;
            Ok(none)
        }
        "GetMediaInfo" => {
            let s = renderer.snapshot();
            Ok(vec![
                ("NrTracks", track_count(&s).to_string()),
                ("MediaDuration", duration(&s)),
                ("CurrentURI", s.uri.clone()),
                ("CurrentURIMetaData", s.metadata.clone()),
                ("NextURI", s.next_uri.clone()),
                ("NextURIMetaData", s.next_metadata.clone()),
                ("PlayMedium", play_medium(&s).to_owned()),
                ("RecordMedium", NOT_IMPLEMENTED.to_owned()),
                ("WriteStatus", NOT_IMPLEMENTED.to_owned()),
            ])
        }
        "GetTransportInfo" => {
            let s = renderer.snapshot();
            Ok(vec![
                ("CurrentTransportState", s.state.upnp_name().to_owned()),
                ("CurrentTransportStatus", s.status.upnp_name().to_owned()),
                ("CurrentSpeed", "1".to_owned()),
            ])
        }
        "GetPositionInfo" => {
            let s = renderer.snapshot();
            let position = if s.uri.is_empty() {
                UNKNOWN_TIME.to_owned()
            } else {
                format_hms(s.position_seconds)
            };
            Ok(vec![
                ("Track", track_count(&s).to_string()),
                ("TrackDuration", duration(&s)),
                ("TrackMetaData", s.metadata.clone()),
                ("TrackURI", s.uri.clone()),
                ("RelTime", position.clone()),
                ("AbsTime", position),
                ("RelCount", COUNTER_NOT_IMPLEMENTED.to_owned()),
                ("AbsCount", COUNTER_NOT_IMPLEMENTED.to_owned()),
            ])
        }
        "GetDeviceCapabilities" => Ok(vec![
            ("PlayMedia", "NETWORK".to_owned()),
            ("RecMedia", NOT_IMPLEMENTED.to_owned()),
            ("RecQualityModes", NOT_IMPLEMENTED.to_owned()),
        ]),
        "GetTransportSettings" => Ok(vec![
            ("PlayMode", "NORMAL".to_owned()),
            ("RecQualityMode", NOT_IMPLEMENTED.to_owned()),
        ]),
        "GetCurrentTransportActions" => {
            Ok(vec![("Actions", transport_actions(&renderer.snapshot()))])
        }
        "Play" => {
            // Only normal speed is supported; tolerate a missing Speed argument.
            if let Ok(speed) = request.arg("Speed")
                && !matches!(speed.trim(), "" | "1")
            {
                return Err(UpnpError::INVALID_ARGS);
            }
            renderer.play()?;
            Ok(none)
        }
        "Pause" => {
            renderer.pause()?;
            Ok(none)
        }
        "Stop" => {
            renderer.stop();
            Ok(none)
        }
        "Seek" => {
            let target = request.arg("Target")?;
            let seconds = match request.arg("Unit")?.trim() {
                "REL_TIME" | "ABS_TIME" => {
                    parse_hms(target).ok_or(UpnpError::ILLEGAL_SEEK_TARGET)?
                }
                // A single-track queue: track 1 is the start of the track.
                "TRACK_NR" if target.trim() == "1" => 0,
                "TRACK_NR" => return Err(UpnpError::ILLEGAL_SEEK_TARGET),
                _ => return Err(UpnpError::SEEK_MODE_NOT_SUPPORTED),
            };
            renderer.seek(seconds)?;
            Ok(none)
        }
        // There is no queue, so there is nothing to skip to.
        "Next" | "Previous" => Err(UpnpError::TRANSITION_NOT_AVAILABLE),
        _ => Err(UpnpError::INVALID_ACTION),
    }
}

fn track_count(s: &TransportSnapshot) -> u8 {
    u8::from(!s.uri.is_empty())
}

fn duration(s: &TransportSnapshot) -> String {
    s.duration_seconds()
        .map(format_hms)
        .unwrap_or_else(|| UNKNOWN_TIME.to_owned())
}

fn play_medium(s: &TransportSnapshot) -> &'static str {
    if s.uri.is_empty() { "NONE" } else { "NETWORK" }
}

fn transport_actions(s: &TransportSnapshot) -> String {
    let actions: &[&str] = match s.state {
        TransportState::NoMedia => &[],
        TransportState::Stopped => &["Play", "Seek"],
        TransportState::Playing => &["Pause", "Stop", "Seek"],
        TransportState::Paused => &["Play", "Stop", "Seek"],
    };
    actions.join(",")
}

/// The evented variables carried in AVTransport's `LastChange`.
pub fn last_change_values(s: &TransportSnapshot) -> Vec<EventVar> {
    let duration = duration(s);
    vec![
        EventVar::new("TransportState", s.state.upnp_name()),
        EventVar::new("TransportStatus", s.status.upnp_name()),
        EventVar::new("TransportPlaySpeed", "1"),
        EventVar::new("CurrentPlayMode", "NORMAL"),
        EventVar::new("PlaybackStorageMedium", play_medium(s)),
        EventVar::new("NumberOfTracks", track_count(s).to_string()),
        EventVar::new("CurrentTrack", track_count(s).to_string()),
        EventVar::new("CurrentTrackDuration", duration.clone()),
        EventVar::new("CurrentMediaDuration", duration),
        EventVar::new("AVTransportURI", s.uri.clone()),
        EventVar::new("AVTransportURIMetaData", s.metadata.clone()),
        EventVar::new("CurrentTrackURI", s.uri.clone()),
        EventVar::new("CurrentTrackMetaData", s.metadata.clone()),
        EventVar::new("NextAVTransportURI", s.next_uri.clone()),
        EventVar::new("NextAVTransportURIMetaData", s.next_metadata.clone()),
        EventVar::new("CurrentTransportActions", transport_actions(s)),
    ]
}
