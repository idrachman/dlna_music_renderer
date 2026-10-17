use std::fmt;

use tokio::sync::watch;

use crate::didl::{self, FormatCheck, TrackMetadata};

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

#[derive(Clone, Debug, PartialEq)]
pub struct TransportSnapshot {
    pub state: TransportState,
    pub uri: String,
    /// The DIDL-Lite document exactly as the control point sent it.
    pub metadata: String,
    /// `metadata`, parsed. `None` when it was empty or unreadable.
    pub track: Option<TrackMetadata>,
    pub volume: u8,
    pub muted: bool,
    pub position_seconds: u64,
}

impl TransportSnapshot {
    pub fn duration_seconds(&self) -> Option<u64> {
        self.track
            .as_ref()?
            .resource_for(&self.uri)?
            .duration_seconds
    }

    pub fn protocol_info(&self) -> Option<&str> {
        self.track
            .as_ref()?
            .resource_for(&self.uri)?
            .protocol_info
            .as_deref()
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
pub struct Renderer {
    pub uuid: String,
    friendly_name: watch::Sender<String>,
    transport: watch::Sender<TransportSnapshot>,
}

impl Renderer {
    pub fn new(uuid: String, friendly_name: String) -> Self {
        Self {
            uuid,
            friendly_name: watch::Sender::new(friendly_name),
            transport: watch::Sender::new(TransportSnapshot {
                state: TransportState::NoMedia,
                uri: String::new(),
                metadata: String::new(),
                track: None,
                volume: 50,
                muted: false,
                position_seconds: 0,
            }),
        }
    }

    pub fn friendly_name(&self) -> String {
        self.friendly_name.borrow().clone()
    }

    /// Renames the renderer. Subscribers re-announce it on the network and
    /// save it to the settings file.
    ///
    /// Returns the name as stored (trimmed).
    #[allow(dead_code)] // Called by the web front-end on port 3200 once it exists.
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
        self.update(|state| {
            state.uri = uri;
            state.metadata = metadata;
            state.track = track;
            state.position_seconds = 0;
            state.state = if state.uri.is_empty() {
                TransportState::NoMedia
            } else {
                TransportState::Stopped
            };
            Ok(())
        })
    }

    pub fn play(&self) -> Result<(), TransportError> {
        self.update(|state| {
            if state.uri.is_empty() {
                return Err(TransportError::NoMedia);
            }
            state.state = TransportState::Playing;
            Ok(())
        })
    }

    pub fn pause(&self) -> Result<(), TransportError> {
        self.update(|state| match state.state {
            TransportState::Playing | TransportState::Paused => {
                state.state = TransportState::Paused;
                Ok(())
            }
            _ => Err(TransportError::TransitionNotAvailable),
        })
    }

    pub fn stop(&self) {
        let _ = self.update(|state| {
            if !state.uri.is_empty() {
                state.state = TransportState::Stopped;
                state.position_seconds = 0;
            }
            Ok(())
        });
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
        })
    }

    pub fn set_volume(&self, volume: u8) {
        let _ = self.update(|state| {
            state.volume = volume.min(100);
            Ok(())
        });
    }

    pub fn set_mute(&self, muted: bool) {
        let _ = self.update(|state| {
            state.muted = muted;
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{FriendlyNameError, Renderer, TransportError, TransportState};

    fn renderer() -> Renderer {
        Renderer::new("test".to_owned(), "Test".to_owned())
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
    fn rejects_formats_other_than_flac_and_aiff() {
        let renderer = renderer();
        assert_eq!(
            renderer.set_uri("http://media/song.mp3".to_owned(), String::new()),
            Err(TransportError::UnsupportedFormat)
        );
        assert_eq!(renderer.snapshot().state, TransportState::NoMedia);
        renderer
            .set_uri("http://media/song.aiff".to_owned(), String::new())
            .unwrap();
    }

    #[test]
    fn changes_notify_subscribers_only_when_state_differs() {
        let renderer = renderer();
        let mut changes = renderer.subscribe();
        renderer.set_volume(50);
        assert!(!changes.has_changed().unwrap());
        renderer.set_volume(70);
        assert!(changes.has_changed().unwrap());
        assert_eq!(changes.borrow_and_update().volume, 70);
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
