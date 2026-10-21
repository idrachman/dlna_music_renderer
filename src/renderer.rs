use std::fmt;

use tokio::sync::watch;

use crate::{
    audio::{Command, PlayerHandle},
    didl::{self, FormatCheck, TrackMetadata},
};

/// UPnP recommends friendly names shorter than 64 characters.
pub const MAX_FRIENDLY_NAME_CHARS: usize = 63;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportState {
    NoMedia,
    Stopped,
    Playing,
    Paused,
}

impl TransportState {
    pub fn upnp_name(self) -> &'static str {
        match self {
            Self::NoMedia => "NO_MEDIA_PRESENT",
            Self::Stopped => "STOPPED",
            Self::Playing => "PLAYING",
            Self::Paused => "PAUSED_PLAYBACK",
        }
    }
}

/// UPnP `TransportStatus`: whether the last playback attempt failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportStatus {
    Ok,
    ErrorOccurred,
}

impl TransportStatus {
    pub fn upnp_name(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::ErrorOccurred => "ERROR_OCCURRED",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TransportSnapshot {
    pub state: TransportState,
    pub status: TransportStatus,
    pub uri: String,
    /// The DIDL-Lite document exactly as the control point sent it.
    pub metadata: String,
    /// `metadata`, parsed. `None` when it was empty or unreadable.
    pub track: Option<TrackMetadata>,
    /// Length reported by the decoder, used when the metadata has none.
    pub decoded_duration_seconds: Option<u64>,
    pub position_seconds: u64,
    /// Identifies the current `SetAVTransportURI`, so late reports from the
    /// player about a previous track are ignored.
    session: u64,
}

impl TransportSnapshot {
    pub fn duration_seconds(&self) -> Option<u64> {
        self.track
            .as_ref()
            .and_then(|track| track.resource_for(&self.uri))
            .and_then(|res| res.duration_seconds)
            .or(self.decoded_duration_seconds)
    }

    pub fn protocol_info(&self) -> Option<&str> {
        self.track
            .as_ref()?
            .resource_for(&self.uri)?
            .protocol_info
            .as_deref()
    }

    fn mime_type(&self) -> Option<String> {
        let track = self.track.as_ref()?;
        Some(track.resource_for(&self.uri)?.mime_type()?.to_owned())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportError {
    NoMedia,
    TransitionNotAvailable,
    UnsupportedFormat,
    IllegalSeekTarget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FriendlyNameError {
    Empty,
    TooLong,
    ControlCharacters,
}

impl fmt::Display for FriendlyNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "the renderer name cannot be empty"),
            Self::TooLong => write!(
                f,
                "the renderer name must be at most {MAX_FRIENDLY_NAME_CHARS} characters"
            ),
            Self::ControlCharacters => {
                write!(f, "the renderer name cannot contain control characters")
            }
        }
    }
}

impl std::error::Error for FriendlyNameError {}

/// Trims a proposed friendly name and checks it is acceptable to advertise.
pub fn validate_friendly_name(name: &str) -> Result<String, FriendlyNameError> {
    let name = name.trim();
    if name.is_empty() {
        Err(FriendlyNameError::Empty)
    } else if name.chars().count() > MAX_FRIENDLY_NAME_CHARS {
        Err(FriendlyNameError::TooLong)
    } else if name.chars().any(char::is_control) {
        Err(FriendlyNameError::ControlCharacters)
    } else {
        Ok(name.to_owned())
    }
}

/// Shared renderer state. Every change is published through `watch`
/// channels, so SSDP, GENA eventing and settings persistence can react
/// without the UPnP handlers knowing about them.
///
/// Transport actions update the state and forward a command to the audio
/// player; the player reports progress back through the `report_*` methods.
pub struct Renderer {
    pub uuid: String,
    friendly_name: watch::Sender<String>,
    transport: watch::Sender<TransportSnapshot>,
    player: PlayerHandle,
}

impl Renderer {
    pub fn new(uuid: String, friendly_name: String, player: PlayerHandle) -> Self {
        Self {
            uuid,
            friendly_name: watch::Sender::new(friendly_name),
            transport: watch::Sender::new(TransportSnapshot {
                state: TransportState::NoMedia,
                status: TransportStatus::Ok,
                uri: String::new(),
                metadata: String::new(),
                track: None,
                decoded_duration_seconds: None,
                position_seconds: 0,
                session: 0,
            }),
            player,
        }
    }

    pub fn friendly_name(&self) -> String {
        self.friendly_name.borrow().clone()
    }

    /// Renames the renderer. Subscribers re-announce it on the network and
    /// save it to the settings file.
    ///
    /// Returns the name as stored (trimmed).
    pub fn set_friendly_name(&self, name: &str) -> Result<String, FriendlyNameError> {
        let name = validate_friendly_name(name)?;
        self.friendly_name.send_if_modified(|current| {
            if *current == name {
                return false;
            }
            current.clone_from(&name);
            true
        });
        Ok(name)
    }

    pub fn subscribe_friendly_name(&self) -> watch::Receiver<String> {
        self.friendly_name.subscribe()
    }

    pub fn snapshot(&self) -> TransportSnapshot {
        self.transport.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<TransportSnapshot> {
        self.transport.subscribe()
    }

    /// Applies `change` and notifies subscribers only if the state differs.
    fn update<T>(
        &self,
        change: impl FnOnce(&mut TransportSnapshot) -> Result<T, TransportError>,
    ) -> Result<T, TransportError> {
        let mut outcome = None;
        self.transport.send_if_modified(|state| {
            let before = state.clone();
            outcome = Some(change(state));
            *state != before
        });
        outcome.expect("send_if_modified always runs the closure")
    }

    pub fn set_uri(&self, uri: String, metadata: String) -> Result<(), TransportError> {
        let track = didl::parse(&metadata);
        if !uri.is_empty() && didl::check_format(&uri, track.as_ref()) == FormatCheck::Unsupported {
            return Err(TransportError::UnsupportedFormat);
        }
        let command = self.update(|state| {
            state.uri = uri;
            state.metadata = metadata;
            state.track = track;
            state.decoded_duration_seconds = None;
            state.position_seconds = 0;
            state.status = TransportStatus::Ok;
            state.session += 1;
            state.state = if state.uri.is_empty() {
                TransportState::NoMedia
            } else {
                TransportState::Stopped
            };
            Ok(Command::Load {
                session: state.session,
                uri: state.uri.clone(),
                mime_type: state.mime_type(),
            })
        })?;
        self.player.send(command);
        Ok(())
    }

    pub fn play(&self) -> Result<(), TransportError> {
        self.update(|state| {
            if state.uri.is_empty() {
                return Err(TransportError::NoMedia);
            }
            state.state = TransportState::Playing;
            state.status = TransportStatus::Ok;
            Ok(())
        })?;
        self.player.send(Command::Play);
        Ok(())
    }

    pub fn pause(&self) -> Result<(), TransportError> {
        self.update(|state| match state.state {
            TransportState::Playing | TransportState::Paused => {
                state.state = TransportState::Paused;
                Ok(())
            }
            _ => Err(TransportError::TransitionNotAvailable),
        })?;
        self.player.send(Command::Pause);
        Ok(())
    }

    pub fn stop(&self) {
        let _ = self.update(|state| {
            if !state.uri.is_empty() {
                state.state = TransportState::Stopped;
                state.position_seconds = 0;
            }
            Ok(())
        });
        self.player.send(Command::Stop);
    }

    pub fn seek(&self, seconds: u64) -> Result<(), TransportError> {
        self.update(|state| {
            if state.uri.is_empty() {
                return Err(TransportError::NoMedia);
            }
            if state
                .duration_seconds()
                .is_some_and(|duration| seconds > duration)
            {
                return Err(TransportError::IllegalSeekTarget);
            }
            state.position_seconds = seconds;
            Ok(())
        })?;
        self.player.send(Command::Seek(seconds));
        Ok(())
    }

    // Reports from the audio player. Each carries the session it belongs
    // to; anything about an earlier track is ignored.

    fn report(&self, session: u64, change: impl FnOnce(&mut TransportSnapshot)) {
        let _ = self.update(|state| {
            if state.session == session {
                change(state);
            }
            Ok(())
        });
    }

    pub fn report_position(&self, session: u64, seconds: u64) {
        self.report(session, |state| {
            if state.state == TransportState::Playing {
                state.position_seconds = seconds;
            }
        });
    }

    pub fn report_duration(&self, session: u64, seconds: u64) {
        self.report(session, |state| {
            state.decoded_duration_seconds = Some(seconds)
        });
    }

    /// The track played to the end. Control points watch for this STOPPED
    /// transition to send the next track.
    pub fn report_track_ended(&self, session: u64) {
        self.report(session, |state| {
            state.state = TransportState::Stopped;
            state.position_seconds = 0;
        });
    }

    pub fn report_failure(&self, session: u64) {
        self.report(session, |state| {
            state.state = TransportState::Stopped;
            state.status = TransportStatus::ErrorOccurred;
            state.position_seconds = 0;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{FriendlyNameError, Renderer, TransportError, TransportState, TransportStatus};
    use crate::audio::{self, Command, PlayerHandle};

    fn renderer() -> Renderer {
        Renderer::new(
            "test".to_owned(),
            "Test".to_owned(),
            PlayerHandle::detached(),
        )
    }

    #[test]
    fn transport_requires_media_before_playback() {
        let renderer = renderer();
        assert_eq!(renderer.play(), Err(TransportError::NoMedia));

        renderer
            .set_uri("http://media/song.flac".to_owned(), String::new())
            .unwrap();
        assert_eq!(renderer.snapshot().state, TransportState::Stopped);
        renderer.play().unwrap();
        assert_eq!(renderer.snapshot().state, TransportState::Playing);
        renderer.pause().unwrap();
        assert_eq!(renderer.snapshot().state, TransportState::Paused);
    }

    #[test]
    fn accepts_symphonia_formats_and_rejects_unsupported_formats() {
        let renderer = renderer();
        assert_eq!(
            renderer.set_uri("http://media/song.opus".to_owned(), String::new()),
            Err(TransportError::UnsupportedFormat)
        );
        assert_eq!(renderer.snapshot().state, TransportState::NoMedia);
        renderer
            .set_uri("http://media/song.mp3".to_owned(), String::new())
            .unwrap();
        renderer
            .set_uri("http://media/song.mp4".to_owned(), String::new())
            .unwrap();
        renderer
            .set_uri("http://media/song.aiff".to_owned(), String::new())
            .unwrap();
    }

    #[test]
    fn changes_notify_subscribers_only_when_state_differs() {
        let renderer = renderer();
        let mut changes = renderer.subscribe();
        renderer.stop();
        assert!(!changes.has_changed().unwrap());
        renderer
            .set_uri("http://media/song.flac".to_owned(), String::new())
            .unwrap();
        assert!(changes.has_changed().unwrap());
        assert_eq!(changes.borrow_and_update().state, TransportState::Stopped);
    }

    #[test]
    fn actions_are_forwarded_to_the_player() {
        let (player, inbox) = audio::channel();
        let renderer = Renderer::new("test".to_owned(), "Test".to_owned(), player);
        renderer
            .set_uri("http://media/song.flac".to_owned(), String::new())
            .unwrap();
        renderer.play().unwrap();
        renderer.seek(10).unwrap();

        match inbox.try_recv() {
            Ok(Command::Load { session, uri, .. }) => {
                assert_eq!(session, 1);
                assert_eq!(uri, "http://media/song.flac");
            }
            other => panic!("expected Load, got {other:?}"),
        }
        assert!(matches!(inbox.try_recv(), Ok(Command::Play)));
        assert!(matches!(inbox.try_recv(), Ok(Command::Seek(10))));
    }

    #[test]
    fn stale_player_reports_are_ignored() {
        let renderer = renderer();
        renderer
            .set_uri("http://media/a.flac".to_owned(), String::new())
            .unwrap();
        renderer.play().unwrap();
        renderer
            .set_uri("http://media/b.flac".to_owned(), String::new())
            .unwrap();
        renderer.play().unwrap();

        renderer.report_failure(1); // about a.flac
        assert_eq!(renderer.snapshot().state, TransportState::Playing);

        renderer.report_position(2, 42);
        assert_eq!(renderer.snapshot().position_seconds, 42);
        renderer.report_failure(2);
        let snapshot = renderer.snapshot();
        assert_eq!(snapshot.state, TransportState::Stopped);
        assert_eq!(snapshot.status, TransportStatus::ErrorOccurred);
    }

    #[test]
    fn friendly_name_is_validated_and_published() {
        let renderer = renderer();
        let names = renderer.subscribe_friendly_name();
        assert_eq!(
            renderer.set_friendly_name("   "),
            Err(FriendlyNameError::Empty)
        );
        assert_eq!(
            renderer.set_friendly_name(&"x".repeat(64)),
            Err(FriendlyNameError::TooLong)
        );
        assert!(!names.has_changed().unwrap());

        assert_eq!(
            renderer.set_friendly_name("  Living Room "),
            Ok("Living Room".to_owned())
        );
        assert!(names.has_changed().unwrap());
        assert_eq!(renderer.friendly_name(), "Living Room");
    }
}
