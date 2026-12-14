//! OpenHome Playlist:1 — renderer-owned queue and playback controls.

use std::sync::{Arc, Mutex, MutexGuard};

use base64::{Engine as _, engine::general_purpose::STANDARD};

use super::{
    description::{ActionSpec, Direction::*, StateVariable as Var},
    soap::{Request, UpnpError},
};
use crate::{
    didl,
    renderer::{ControlProtocol, Renderer, TransportSnapshot, TransportState},
    xml,
};

const MAX_TRACKS: usize = 1000;
const MAX_TRACKS_VALUE: &str = "1000";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistTrack {
    pub id: u32,
    pub uri: String,
    pub metadata: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaylistSnapshot {
    pub tracks: Vec<PlaylistTrack>,
    pub play_order: Vec<u32>,
    pub current_id: u32,
    pub repeat: bool,
    pub shuffle: bool,
    pub token: u32,
    pub armed_next_id: Option<u32>,
}

impl PlaylistSnapshot {
    pub fn evented_properties(&self, transport: &TransportSnapshot) -> Vec<(&'static str, String)> {
        vec![
            (
                "TransportState",
                transport_state(transport.state).to_owned(),
            ),
            ("Repeat", bool_value(self.repeat).to_owned()),
            ("Shuffle", bool_value(self.shuffle).to_owned()),
            ("Id", self.current_id.to_string()),
            ("TracksMax", MAX_TRACKS_VALUE.to_owned()),
            (
                "ProtocolInfo",
                super::connection_manager::sink_protocol_info(),
            ),
            ("IdArray", encode_id_array(&self.tracks)),
        ]
    }

    fn track(&self, id: u32) -> Option<&PlaylistTrack> {
        self.tracks.iter().find(|track| track.id == id)
    }

    fn next_id(&self) -> Option<u32> {
        let current = self.play_order.iter().position(|id| *id == self.current_id);
        match current {
            Some(index) if index + 1 < self.play_order.len() => {
                self.play_order.get(index + 1).copied()
            }
            Some(_) if self.repeat => self.play_order.first().copied(),
            Some(_) => None,
            None => self.play_order.first().copied(),
        }
    }

    fn previous_id(&self) -> Option<u32> {
        let current = self.play_order.iter().position(|id| *id == self.current_id);
        match current {
            Some(index) if index > 0 => self.play_order.get(index - 1).copied(),
            Some(0) if self.repeat => self.play_order.last().copied(),
            Some(_) => None,
            None => self.play_order.first().copied(),
        }
    }
}

pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        name: "Play",
        args: &[],
    },
    ActionSpec {
        name: "Pause",
        args: &[],
    },
    ActionSpec {
        name: "Stop",
        args: &[],
    },
    ActionSpec {
        name: "Next",
        args: &[],
    },
    ActionSpec {
        name: "Previous",
        args: &[],
    },
    ActionSpec {
        name: "SetRepeat",
        args: &[("Value", In, "Repeat")],
    },
    ActionSpec {
        name: "Repeat",
        args: &[("Value", Out, "Repeat")],
    },
    ActionSpec {
        name: "SetShuffle",
        args: &[("Value", In, "Shuffle")],
    },
    ActionSpec {
        name: "Shuffle",
        args: &[("Value", Out, "Shuffle")],
    },
    ActionSpec {
        name: "SeekSecondAbsolute",
        args: &[("Value", In, "A_ARG_TYPE_SeekSecondAbsolute_Value")],
    },
    ActionSpec {
        name: "SeekSecondRelative",
        args: &[("Value", In, "A_ARG_TYPE_SeekSecondRelative_Value")],
    },
    ActionSpec {
        name: "SeekId",
        args: &[("Value", In, "Id")],
    },
    ActionSpec {
        name: "SeekIndex",
        args: &[("Value", In, "A_ARG_TYPE_SeekIndex_Value")],
    },
    ActionSpec {
        name: "TransportState",
        args: &[("Value", Out, "TransportState")],
    },
    ActionSpec {
        name: "Id",
        args: &[("Value", Out, "Id")],
    },
    ActionSpec {
        name: "Read",
        args: &[
            ("Id", In, "Id"),
            ("Uri", Out, "A_ARG_TYPE_Read_Uri"),
            ("Metadata", Out, "A_ARG_TYPE_Read_Metadata"),
        ],
    },
    ActionSpec {
        name: "ReadList",
        args: &[
            ("IdList", In, "A_ARG_TYPE_ReadList_IdList"),
            ("TrackList", Out, "A_ARG_TYPE_ReadList_TrackList"),
        ],
    },
    ActionSpec {
        name: "Insert",
        args: &[
            ("AfterId", In, "Id"),
            ("Uri", In, "A_ARG_TYPE_Insert_Uri"),
            ("Metadata", In, "A_ARG_TYPE_Insert_Metadata"),
            ("NewId", Out, "Id"),
        ],
    },
    ActionSpec {
        name: "DeleteId",
        args: &[("Value", In, "Id")],
    },
    ActionSpec {
        name: "DeleteAll",
        args: &[],
    },
    ActionSpec {
        name: "TracksMax",
        args: &[("Value", Out, "TracksMax")],
    },
    ActionSpec {
        name: "IdArray",
        args: &[
            ("Token", Out, "A_ARG_TYPE_IdArray_Token"),
            ("Array", Out, "IdArray"),
        ],
    },
    ActionSpec {
        name: "IdArrayChanged",
        args: &[
            ("Token", In, "A_ARG_TYPE_IdArrayChanged_Token"),
            ("Value", Out, "A_ARG_TYPE_IdArrayChanged_Value"),
        ],
    },
    ActionSpec {
        name: "ProtocolInfo",
        args: &[("Value", Out, "ProtocolInfo")],
    },
];

pub const STATE_VARIABLES: &[Var] = &[
    Var::new("TransportState", "string")
        .allowed(&["Buffering", "Paused", "Playing", "Stopped"])
        .evented(),
    Var::new("Repeat", "boolean").evented(),
    Var::new("Shuffle", "boolean").evented(),
    Var::new("Id", "ui4").evented(),
    Var::new("TracksMax", "ui4").evented(),
    Var::new("ProtocolInfo", "string").evented(),
    Var::new("IdArray", "bin.base64").evented(),
    Var::new("A_ARG_TYPE_SeekSecondAbsolute_Value", "ui4"),
    Var::new("A_ARG_TYPE_SeekSecondRelative_Value", "i4"),
    Var::new("A_ARG_TYPE_SeekIndex_Value", "ui4"),
    Var::new("A_ARG_TYPE_Read_Uri", "string"),
    Var::new("A_ARG_TYPE_Read_Metadata", "string"),
    Var::new("A_ARG_TYPE_ReadList_IdList", "string"),
    Var::new("A_ARG_TYPE_ReadList_TrackList", "string"),
    Var::new("A_ARG_TYPE_Insert_Uri", "string"),
    Var::new("A_ARG_TYPE_Insert_Metadata", "string"),
    Var::new("A_ARG_TYPE_IdArray_Token", "ui4"),
    Var::new("A_ARG_TYPE_IdArrayChanged_Token", "ui4"),
    Var::new("A_ARG_TYPE_IdArrayChanged_Value", "boolean"),
];

pub struct OpenHomePlaylist {
    renderer: Arc<Renderer>,
    state: Mutex<PlaylistSnapshot>,
    next_id: Mutex<u32>,
    revision: tokio::sync::watch::Sender<u64>,
}

impl OpenHomePlaylist {
    pub fn new(renderer: Arc<Renderer>) -> Arc<Self> {
        let (revision, _) = tokio::sync::watch::channel(0);
        Arc::new(Self {
            renderer,
            state: Mutex::new(PlaylistSnapshot::default()),
            next_id: Mutex::new(1),
            revision,
        })
    }

    fn state(&self) -> MutexGuard<'_, PlaylistSnapshot> {
        self.state.lock().expect("OpenHome playlist state poisoned")
    }

    pub fn snapshot(&self) -> PlaylistSnapshot {
        self.state().clone()
    }

    /// Reads the queue under its lock, without copying it.
    pub fn with_queue<R>(&self, read: impl FnOnce(&PlaylistSnapshot) -> R) -> R {
        read(&self.state())
    }

    #[cfg(test)]
    pub fn replace_state(&self, state: PlaylistSnapshot) {
        *self.state() = state;
    }

    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.revision.subscribe()
    }

    fn changed(&self) {
        self.revision
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    pub fn observe_transport(
        &self,
        before: &TransportSnapshot,
        after: &TransportSnapshot,
    ) -> Result<(), UpnpError> {
        let next_track_started = before.next_uri == after.uri
            && !before.next_uri.is_empty()
            && after.next_uri.is_empty();
        if before.uri == after.uri && !next_track_started {
            return Ok(());
        }
        {
            let mut state = self.state();
            let Some(id) = state.armed_next_id else {
                return Ok(());
            };
            if after.uri != state.track(id).map_or("", |track| track.uri.as_str()) {
                return Ok(());
            }
            state.current_id = id;
            state.armed_next_id = None;
        }
        self.changed();
        self.arm_next()
    }

    fn arm_next(&self) -> Result<(), UpnpError> {
        let mut state = self.state();
        let has_current = state.current_id != 0 && !self.renderer.snapshot().uri.is_empty();
        let next_id = has_current.then(|| state.next_id()).flatten();
        match next_id.and_then(|id| state.track(id).cloned()) {
            Some(track) => {
                self.renderer
                    .set_next_uri(track.uri, track.metadata)
                    .map_err(UpnpError::from)?;
            }
            None => {
                self.renderer
                    .set_next_uri(String::new(), String::new())
                    .map_err(UpnpError::from)?;
            }
        }
        state.armed_next_id = next_id;
        Ok(())
    }

    fn start_selected(&self) -> Result<(), UpnpError> {
        let track = {
            let state = self.state();
            state
                .track(state.current_id)
                .cloned()
                .ok_or(UpnpError::NO_CONTENTS)?
        };
        let transport = self.renderer.snapshot();
        self.renderer
            .set_uri(track.uri, track.metadata)
            .map_err(UpnpError::from)?;
        match transport.state {
            TransportState::Playing => self.renderer.play().map_err(UpnpError::from)?,
            TransportState::Paused => {
                self.renderer.play().map_err(UpnpError::from)?;
                self.renderer.pause().map_err(UpnpError::from)?;
            }
            TransportState::NoMedia | TransportState::Stopped => {}
        }
        self.arm_next()?;
        Ok(())
    }

    fn play(&self) -> Result<(), UpnpError> {
        let (track, uri_matches) = {
            let mut state = self.state();
            if state.current_id == 0 {
                state.current_id = state.play_order.first().copied().unwrap_or_default();
            }
            let track = state
                .track(state.current_id)
                .cloned()
                .ok_or(UpnpError::NO_CONTENTS)?;
            let snapshot = self.renderer.snapshot();
            let matches = snapshot.uri == track.uri && snapshot.metadata == track.metadata;
            (track, matches)
        };
        if !uri_matches {
            self.renderer
                .set_uri(track.uri, track.metadata)
                .map_err(UpnpError::from)?;
        }
        self.renderer.play().map_err(UpnpError::from)?;
        self.arm_next()?;
        self.changed();
        Ok(())
    }

    fn select_id(&self, id: u32) -> Result<(), UpnpError> {
        {
            let mut state = self.state();
            if state.track(id).is_none() {
                return Err(UpnpError::INVALID_ARGS);
            }
            state.current_id = id;
        }
        self.start_selected()?;
        self.changed();
        Ok(())
    }

    fn advance(&self, previous: bool) -> Result<(), UpnpError> {
        let id = {
            let mut state = self.state();
            let id = if previous {
                state.previous_id()
            } else {
                state.next_id()
            };
            let id = id.ok_or(UpnpError::NO_CONTENTS)?;
            state.current_id = id;
            id
        };
        let _ = id;
        self.start_selected()?;
        self.changed();
        Ok(())
    }

    pub fn invoke(&self, request: &Request) -> Result<Vec<(&'static str, String)>, UpnpError> {
        let result = self.dispatch(request);
        let drives_playback = matches!(
            request.action.as_str(),
            "Play"
                | "Pause"
                | "Stop"
                | "Next"
                | "Previous"
                | "SeekSecondAbsolute"
                | "SeekSecondRelative"
                | "SeekId"
                | "SeekIndex"
        );
        if drives_playback && result.is_ok() {
            self.renderer.set_controller(ControlProtocol::OpenHome);
        }
        result
    }

    fn dispatch(&self, request: &Request) -> Result<Vec<(&'static str, String)>, UpnpError> {
        let empty = Vec::new();
        match request.action.as_str() {
            "Play" => {
                self.play()?;
                Ok(empty)
            }
            "Pause" => {
                self.renderer.pause().map_err(UpnpError::from)?;
                self.changed();
                Ok(empty)
            }
            "Stop" => {
                self.renderer.stop();
                self.changed();
                Ok(empty)
            }
            "Next" => {
                self.advance(false)?;
                Ok(empty)
            }
            "Previous" => {
                self.advance(true)?;
                Ok(empty)
            }
            "SetRepeat" => {
                let repeat = parse_bool(request.arg("Value")?)?;
                self.state().repeat = repeat;
                self.arm_next()?;
                self.changed();
                Ok(empty)
            }
            "Repeat" => Ok(vec![("Value", bool_value(self.state().repeat).to_owned())]),
            "SetShuffle" => {
                let shuffle = parse_bool(request.arg("Value")?)?;
                let mut state = self.state();
                if shuffle != state.shuffle {
                    state.shuffle = shuffle;
                    if shuffle {
                        shuffle_order(&mut state);
                    } else {
                        state.play_order = state.tracks.iter().map(|track| track.id).collect();
                    }
                }
                drop(state);
                self.arm_next()?;
                self.changed();
                Ok(empty)
            }
            "Shuffle" => Ok(vec![("Value", bool_value(self.state().shuffle).to_owned())]),
            "SeekSecondAbsolute" => {
                let value = parse_u64(request.arg("Value")?)?;
                self.renderer.seek(value).map_err(UpnpError::from)?;
                Ok(empty)
            }
            "SeekSecondRelative" => {
                let offset = request
                    .arg("Value")?
                    .trim()
                    .parse::<i64>()
                    .map_err(|_| UpnpError::INVALID_ARGS)?;
                let position = i64::try_from(self.renderer.snapshot().position_seconds)
                    .map_err(|_| UpnpError::ILLEGAL_SEEK_TARGET)?;
                let target = position
                    .checked_add(offset)
                    .filter(|target| *target >= 0)
                    .ok_or(UpnpError::ILLEGAL_SEEK_TARGET)?;
                self.renderer.seek(target as u64).map_err(UpnpError::from)?;
                Ok(empty)
            }
            "SeekId" => {
                let id = parse_u32(request.arg("Value")?)?;
                self.select_id(id)?;
                Ok(empty)
            }
            "SeekIndex" => {
                let index = parse_usize(request.arg("Value")?)?;
                let id = self
                    .state()
                    .play_order
                    .get(index)
                    .copied()
                    .ok_or(UpnpError::INVALID_ARGS)?;
                self.select_id(id)?;
                Ok(empty)
            }
            "TransportState" => Ok(vec![(
                "Value",
                transport_state(self.renderer.snapshot().state).to_owned(),
            )]),
            "Id" => Ok(vec![("Value", self.state().current_id.to_string())]),
            "Read" => {
                let id = parse_u32(request.arg("Id")?)?;
                let state = self.state();
                let track = state.track(id).ok_or(UpnpError::INVALID_ARGS)?;
                Ok(vec![
                    ("Uri", track.uri.clone()),
                    ("Metadata", track.metadata.clone()),
                ])
            }
            "ReadList" => {
                let ids = parse_id_list(request.arg("IdList")?)?;
                let state = self.state();
                let mut tracks = String::from("<TrackList>");
                for id in ids {
                    let track = state.track(id).ok_or(UpnpError::INVALID_ARGS)?;
                    use std::fmt::Write as _;
                    let _ = write!(
                        tracks,
                        "<Entry><Id>{}</Id><Uri>{}</Uri><Metadata>{}</Metadata></Entry>",
                        track.id,
                        xml::escape(&track.uri),
                        xml::escape(&track.metadata)
                    );
                }
                tracks.push_str("</TrackList>");
                Ok(vec![("TrackList", tracks)])
            }
            "Insert" => {
                let after_id = parse_u32(request.arg("AfterId")?)?;
                let uri = request.arg("Uri")?.trim().to_owned();
                if uri.is_empty() {
                    return Err(UpnpError::INVALID_ARGS);
                }
                let metadata = request.arg("Metadata")?.to_owned();
                self.renderer
                    .check_playable(&uri, didl::parse(&metadata).as_ref())
                    .map_err(UpnpError::from)?;
                let mut state = self.state();
                if state.tracks.len() >= MAX_TRACKS {
                    return Err(UpnpError::PLAYLIST_FULL);
                }
                let index = if after_id == 0 {
                    0
                } else {
                    state
                        .tracks
                        .iter()
                        .position(|track| track.id == after_id)
                        .map(|index| index + 1)
                        .ok_or(UpnpError::INVALID_ARGS)?
                };
                let mut next_id = self.next_id.lock().expect("OpenHome track ID poisoned");
                let id = *next_id;
                *next_id = next_id.checked_add(1).ok_or(UpnpError::PLAYLIST_FULL)?;
                state
                    .tracks
                    .insert(index, PlaylistTrack { id, uri, metadata });
                if state.shuffle {
                    let order_index = state
                        .play_order
                        .iter()
                        .position(|queued| *queued == after_id)
                        .map_or(0, |index| index + 1);
                    state.play_order.insert(order_index, id);
                } else {
                    state.play_order = state.tracks.iter().map(|track| track.id).collect();
                }
                state.token = state.token.wrapping_add(1);
                drop(next_id);
                drop(state);
                self.arm_next()?;
                self.changed();
                Ok(vec![("NewId", id.to_string())])
            }
            "DeleteId" => {
                let id = parse_u32(request.arg("Value")?)?;
                let (was_current, replacement) = {
                    let mut state = self.state();
                    let index = state
                        .tracks
                        .iter()
                        .position(|track| track.id == id)
                        .ok_or(UpnpError::INVALID_ARGS)?;
                    let was_current = state.current_id == id;
                    let playback_index = state
                        .play_order
                        .iter()
                        .position(|queued| *queued == id)
                        .unwrap_or_default();
                    state.tracks.remove(index);
                    state.play_order.retain(|queued| *queued != id);
                    state.token = state.token.wrapping_add(1);
                    if was_current {
                        state.current_id = state
                            .play_order
                            .get(playback_index.min(state.play_order.len().saturating_sub(1)))
                            .copied()
                            .unwrap_or_default();
                    }
                    (was_current, state.current_id)
                };
                if was_current {
                    if replacement == 0 {
                        self.renderer
                            .set_uri(String::new(), String::new())
                            .map_err(UpnpError::from)?;
                        self.arm_next()?;
                    } else {
                        self.start_selected()?;
                    }
                } else {
                    self.arm_next()?;
                }
                self.changed();
                Ok(empty)
            }
            "DeleteAll" => {
                {
                    let mut state = self.state();
                    state.tracks.clear();
                    state.play_order.clear();
                    state.current_id = 0;
                    state.armed_next_id = None;
                    state.token = state.token.wrapping_add(1);
                }
                self.renderer
                    .set_uri(String::new(), String::new())
                    .map_err(UpnpError::from)?;
                self.arm_next()?;
                self.changed();
                Ok(empty)
            }
            "TracksMax" => Ok(vec![("Value", MAX_TRACKS_VALUE.to_owned())]),
            "IdArray" => {
                let state = self.state();
                Ok(vec![
                    ("Token", state.token.to_string()),
                    ("Array", encode_id_array(&state.tracks)),
                ])
            }
            "IdArrayChanged" => {
                let token = parse_u32(request.arg("Token")?)?;
                Ok(vec![(
                    "Value",
                    bool_value(token != self.state().token).to_owned(),
                )])
            }
            "ProtocolInfo" => Ok(vec![(
                "Value",
                super::connection_manager::sink_protocol_info(),
            )]),
            _ => Err(UpnpError::INVALID_ACTION),
        }
    }
}

fn transport_state(state: TransportState) -> &'static str {
    match state {
        TransportState::NoMedia | TransportState::Stopped => "Stopped",
        TransportState::Playing => "Playing",
        TransportState::Paused => "Paused",
    }
}

fn bool_value(value: bool) -> &'static str {
    if value { "1" } else { "0" }
}

fn parse_bool(value: &str) -> Result<bool, UpnpError> {
    match value.trim() {
        "1" | "true" | "True" => Ok(true),
        "0" | "false" | "False" => Ok(false),
        _ => Err(UpnpError::INVALID_ARGS),
    }
}

fn parse_u32(value: &str) -> Result<u32, UpnpError> {
    value.trim().parse().map_err(|_| UpnpError::INVALID_ARGS)
}

fn parse_u64(value: &str) -> Result<u64, UpnpError> {
    value.trim().parse().map_err(|_| UpnpError::INVALID_ARGS)
}

fn parse_usize(value: &str) -> Result<usize, UpnpError> {
    value.trim().parse().map_err(|_| UpnpError::INVALID_ARGS)
}

fn parse_id_list(value: &str) -> Result<Vec<u32>, UpnpError> {
    value
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|part| !part.is_empty())
        .map(parse_u32)
        .collect()
}

fn encode_id_array(tracks: &[PlaylistTrack]) -> String {
    let bytes: Vec<u8> = tracks
        .iter()
        .flat_map(|track| track.id.to_be_bytes())
        .collect();
    STANDARD.encode(bytes)
}

fn shuffle_order(state: &mut PlaylistSnapshot) {
    state.play_order = state.tracks.iter().map(|track| track.id).collect();
    let mut random = uuid::Uuid::new_v4().as_u128() as u64;
    for index in (1..state.play_order.len()).rev() {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        state
            .play_order
            .swap(index, (random as usize) % (index + 1));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use base64::{Engine as _, engine::general_purpose::STANDARD};

    use super::{OpenHomePlaylist, PlaylistSnapshot, PlaylistTrack, encode_id_array};
    use crate::{
        audio::{self, Command},
        renderer::{ControlProtocol, Renderer, TransportState},
        upnp::soap::Request,
    };

    fn request(action: &str, args: &str) -> Request {
        Request::parse(&format!(
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><u:{action} xmlns:u="urn:av-openhome-org:service:Playlist:1">{args}</u:{action}></s:Body></s:Envelope>"#
        ))
        .unwrap()
    }

    fn playlist() -> (
        Arc<OpenHomePlaylist>,
        Arc<Renderer>,
        std::sync::mpsc::Receiver<audio::Command>,
    ) {
        let (player, inbox) = audio::channel();
        let renderer = Arc::new(Renderer::new("test".to_owned(), "Test".to_owned(), player));
        (
            OpenHomePlaylist::new(Arc::clone(&renderer)),
            renderer,
            inbox,
        )
    }

    fn insert(playlist: &OpenHomePlaylist, after: u32, uri: &str) -> u32 {
        playlist
            .invoke(&request(
                "Insert",
                &format!("<AfterId>{after}</AfterId><Uri>{uri}</Uri><Metadata></Metadata>"),
            ))
            .unwrap()[0]
            .1
            .parse()
            .unwrap()
    }

    #[test]
    fn queue_order_advances_and_repeat_wraps() {
        let mut state = PlaylistSnapshot {
            tracks: vec![
                PlaylistTrack {
                    id: 1,
                    uri: "a".into(),
                    metadata: String::new(),
                },
                PlaylistTrack {
                    id: 2,
                    uri: "b".into(),
                    metadata: String::new(),
                },
            ],
            play_order: vec![1, 2],
            current_id: 2,
            ..PlaylistSnapshot::default()
        };
        assert_eq!(state.next_id(), None);
        state.repeat = true;
        assert_eq!(state.next_id(), Some(1));
        assert_eq!(state.previous_id(), Some(1));
    }

    #[test]
    fn insert_read_delete_updates_the_renderer_owned_queue() {
        let (playlist, _renderer, _inbox) = playlist();
        let first = insert(&playlist, 0, "http://media/a.flac");
        let second = insert(&playlist, first, "http://media/b.flac");

        assert_eq!((first, second), (1, 2));
        assert_eq!(
            playlist
                .invoke(&request("Read", &format!("<Id>{second}</Id>")))
                .unwrap(),
            vec![
                ("Uri", "http://media/b.flac".to_owned()),
                ("Metadata", String::new()),
            ]
        );
        playlist
            .invoke(&request("DeleteId", &format!("<Value>{first}</Value>")))
            .unwrap();
        assert_eq!(
            playlist
                .snapshot()
                .tracks
                .iter()
                .map(|track| track.id)
                .collect::<Vec<_>>(),
            vec![second]
        );
    }

    #[test]
    fn deleting_the_selected_track_uses_the_shuffled_successor() {
        let (playlist, renderer, _inbox) = playlist();
        insert(&playlist, 0, "http://media/a.flac");
        insert(&playlist, 1, "http://media/b.flac");
        insert(&playlist, 2, "http://media/c.flac");
        {
            let mut state = playlist.state();
            state.shuffle = true;
            state.play_order = vec![3, 1, 2];
            state.current_id = 1;
        }

        playlist
            .invoke(&request("DeleteId", "<Value>1</Value>"))
            .unwrap();

        assert_eq!(playlist.snapshot().current_id, 2);
        assert_eq!(renderer.snapshot().uri, "http://media/b.flac");
    }

    #[test]
    fn playlist_commands_use_the_existing_renderer_and_gapless_next_track() {
        let (playlist, renderer, inbox) = playlist();
        let first = insert(&playlist, 0, "http://media/a.flac");
        insert(&playlist, first, "http://media/b.flac");
        while inbox.try_recv().is_ok() {}

        playlist.invoke(&request("Play", "")).unwrap();
        assert_eq!(renderer.snapshot().uri, "http://media/a.flac");
        assert_eq!(renderer.snapshot().state, TransportState::Playing);
        assert!(
            matches!(inbox.try_recv(), Ok(Command::Load { uri, .. }) if uri == "http://media/a.flac")
        );
        assert!(matches!(inbox.try_recv(), Ok(Command::Play)));
        let next_session = match inbox.try_recv() {
            Ok(Command::LoadNext { session, uri, .. }) if uri == "http://media/b.flac" => session,
            other => panic!("expected next-track preload command, got {other:?}"),
        };
        let before = renderer.snapshot();
        renderer.report_next_track_started(next_session);
        playlist
            .observe_transport(&before, &renderer.snapshot())
            .unwrap();
        assert_eq!(playlist.snapshot().current_id, 2);
    }

    #[test]
    fn playback_actions_mark_openhome_as_the_controller() {
        let (playlist, renderer, _inbox) = playlist();
        insert(&playlist, 0, "http://media/a.flac");
        // Editing the queue does not take over playback.
        assert_eq!(renderer.controller(), None);
        // A failed action does not either.
        renderer.set_controller(ControlProtocol::UpnpAv);
        assert!(
            playlist
                .invoke(&request("SeekId", "<Value>99</Value>"))
                .is_err()
        );
        assert_eq!(renderer.controller(), Some(ControlProtocol::UpnpAv));

        playlist.invoke(&request("Play", "")).unwrap();
        assert_eq!(renderer.controller(), Some(ControlProtocol::OpenHome));
    }

    #[test]
    fn unsupported_tracks_are_rejected_when_inserted() {
        let (playlist, renderer, _inbox) = playlist();
        assert_eq!(
            playlist
                .invoke(&request(
                    "Insert",
                    "<AfterId>0</AfterId><Uri>http://media/a.opus</Uri><Metadata></Metadata>"
                ))
                .unwrap_err(),
            super::UpnpError::ILLEGAL_MIME_TYPE
        );
        assert!(playlist.snapshot().tracks.is_empty());
        assert_eq!(renderer.snapshot().state, TransportState::NoMedia);
    }

    #[test]
    fn dsd_tracks_are_rejected_when_inserted_with_dop_off() {
        let renderer = Renderer::new("test".to_owned(), "Test".to_owned(), audio::channel().0);
        let playlist = OpenHomePlaylist::new(Arc::new(renderer.with_dop(false)));

        let error = playlist
            .invoke(&request(
                "Insert",
                "<AfterId>0</AfterId><Uri>http://media/a.dsf</Uri><Metadata></Metadata>",
            ))
            .unwrap_err();

        assert_eq!(error.description, "DSD as DoP not supported");
        assert!(playlist.snapshot().tracks.is_empty());
    }

    #[test]
    fn id_array_is_a_base64_encoded_big_endian_id_sequence() {
        let tracks = [PlaylistTrack {
            id: 0x0102_0304,
            uri: "a".into(),
            metadata: String::new(),
        }];
        assert_eq!(
            STANDARD.decode(encode_id_array(&tracks)).unwrap(),
            [1, 2, 3, 4]
        );
    }
}
