use std::{
    fmt,
    sync::atomic::{AtomicU8, Ordering},
};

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
    /// What the decoder found, for display, e.g. `FLAC 16-bit 44.1 kHz`.
    pub decoded_format: Option<String>,
    /// Why the current track failed to play, for display. `None` unless
    /// `status` is `ErrorOccurred`.
    pub failure: Option<String>,
    pub position_seconds: u64,
    /// Tracks that have started playing since launch (OpenHome Time's
    /// `TrackCount`). Pausing and resuming a track does not count again.
    pub track_count: u32,
    /// The session last counted in `track_count`.
    counted_session: u64,
    /// The track to follow the current one (`SetNextAVTransportURI`), played
    /// gaplessly when its format matches. Empty when none is set.
    pub next_uri: String,
    pub next_metadata: String,
    next_track: Option<TrackMetadata>,
    /// Identifies the current `SetAVTransportURI`, so late reports from the
    /// player about a previous track are ignored.
    session: u64,
    /// The session the next track will have once it starts playing.
    next_session: u64,
    /// The last session number handed out, current or next.
    sessions_issued: u64,
}

impl TransportSnapshot {
    fn issue_session(&mut self) -> u64 {
        self.sessions_issued += 1;
        self.sessions_issued
    }

    /// Counts the current track as started, once per session.
    fn count_track_start(&mut self) {
        if self.counted_session != self.session {
            self.counted_session = self.session;
            self.track_count = self.track_count.wrapping_add(1);
        }
    }

    fn clear_next(&mut self) {
        self.next_uri.clear();
        self.next_metadata.clear();
        self.next_track = None;
        self.next_session = 0;
    }

    pub fn duration_seconds(&self) -> Option<u64> {
        self.track
            .as_ref()
            .and_then(|track| track.duration_of(&self.uri))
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
        mime_type_of(self.track.as_ref(), &self.uri)
    }
}

fn mime_type_of(track: Option<&TrackMetadata>, uri: &str) -> Option<String> {
    Some(track?.resource_for(uri)?.mime_type()?.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportError {
    NoMedia,
    TransitionNotAvailable,
    UnsupportedFormat,
    /// A DSD track, while DoP is turned off in the settings.
    DopNotSupported,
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
/// The protocol a control point last used to drive playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlProtocol {
    /// UPnP AV / DLNA `AVTransport`.
    UpnpAv,
    /// OpenHome `Playlist`.
    OpenHome,
}

impl ControlProtocol {
    const NONE: u8 = 0;

    fn to_u8(self) -> u8 {
        match self {
            Self::UpnpAv => 1,
            Self::OpenHome => 2,
        }
    }

    fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::UpnpAv),
            2 => Some(Self::OpenHome),
            _ => None,
        }
    }
}

/// Transport actions update the state and forward a command to the audio
/// player; the player reports progress back through the `report_*` methods.
pub struct Renderer {
    pub uuid: String,
    friendly_name: watch::Sender<String>,
    transport: watch::Sender<TransportSnapshot>,
    player: PlayerHandle,
    /// A `ControlProtocol` as `u8`, or `ControlProtocol::NONE`. Kept out of
    /// the transport snapshot so recording it never triggers an event.
    controller: AtomicU8,
    /// Whether DSD tracks are accepted, to be sent as DoP.
    dop: bool,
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
                decoded_format: None,
                failure: None,
                position_seconds: 0,
                track_count: 0,
                counted_session: 0,
                next_uri: String::new(),
                next_metadata: String::new(),
                next_track: None,
                session: 0,
                next_session: 0,
                sessions_issued: 0,
            }),
            player,
            controller: AtomicU8::new(ControlProtocol::NONE),
            dop: true,
        }
    }

    /// Sets whether DSD tracks are accepted (`[audio] dop`).
    pub fn with_dop(mut self, dop: bool) -> Self {
        self.dop = dop;
        self
    }

    /// Refuses a track that is known, before fetching it, to be unplayable,
    /// so the control point hears why. One that gives nothing away is
    /// accepted, and the player judges it once it has the stream.
    pub fn check_playable(
        &self,
        uri: &str,
        track: Option<&TrackMetadata>,
    ) -> Result<(), TransportError> {
        if didl::check_format(uri, track) == FormatCheck::Unsupported {
            tracing::warn!(%uri, "the control point sent a track in a format this renderer cannot play, so it was refused");
            return Err(TransportError::UnsupportedFormat);
        }
        if !self.dop && didl::is_dsd(uri, track) {
            tracing::warn!(%uri, "the control point sent a DSD track while DoP is turned off, so it was refused");
            return Err(TransportError::DopNotSupported);
        }
        Ok(())
    }

    /// Records the protocol of a transport action that just succeeded.
    pub fn set_controller(&self, protocol: ControlProtocol) {
        self.controller.store(protocol.to_u8(), Ordering::Relaxed);
    }

    /// The protocol that last drove playback; `None` until one has.
    pub fn controller(&self) -> Option<ControlProtocol> {
        ControlProtocol::from_u8(self.controller.load(Ordering::Relaxed))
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
        if !uri.is_empty() {
            self.check_playable(&uri, track.as_ref())?;
        }
        let command = self.update(|state| {
            state.uri = uri;
            state.metadata = metadata;
            state.track = track;
            state.decoded_duration_seconds = None;
            state.decoded_format = None;
            state.position_seconds = 0;
            state.status = TransportStatus::Ok;
            state.failure = None;
            state.session = state.issue_session();
            // A new current track starts a new sequence; the control point
            // sends the track to follow it afterwards.
            state.clear_next();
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

    /// Sets the track to play when the current one ends. An empty `uri`
    /// clears it.
    pub fn set_next_uri(&self, uri: String, metadata: String) -> Result<(), TransportError> {
        let track = didl::parse(&metadata);
        if !uri.is_empty() {
            self.check_playable(&uri, track.as_ref())?;
        }
        let command = self.update(|state| {
            if uri.is_empty() {
                state.clear_next();
                return Ok(Command::ClearNext);
            }
            let mime_type = mime_type_of(track.as_ref(), &uri);
            state.next_session = state.issue_session();
            state.next_uri = uri;
            state.next_metadata = metadata;
            state.next_track = track;
            Ok(Command::LoadNext {
                session: state.next_session,
                uri: state.next_uri.clone(),
                mime_type,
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
            state.failure = None;
            state.count_track_start();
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
        self.report_applied(session, change);
    }

    /// Like [`Self::report`], and says whether the report was about the
    /// current track and so took effect.
    fn report_applied(&self, session: u64, change: impl FnOnce(&mut TransportSnapshot)) -> bool {
        let mut applied = false;
        let _ = self.update(|state| {
            if state.session == session {
                change(state);
                applied = true;
            }
            Ok(())
        });
        applied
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

    pub fn report_format(&self, session: u64, description: String) {
        self.report(session, |state| state.decoded_format = Some(description));
    }

    /// The track played to the end. Control points watch for this STOPPED
    /// transition to send the next track.
    pub fn report_track_ended(&self, session: u64) {
        let applied = self.report_applied(session, |state| {
            state.state = TransportState::Stopped;
            state.position_seconds = 0;
        });
        if !applied {
            tracing::warn!(
                session,
                "a track ended but the control point had already moved to another track, so STOPPED was not reported"
            );
        }
    }

    /// The player moved on to the next track, whose session is `session`.
    /// It becomes the current track; control points watch for the change of
    /// `CurrentTrackURI` to send the one after it.
    pub fn report_next_track_started(&self, session: u64) {
        let _ = self.update(|state| {
            if state.next_session != session || state.next_uri.is_empty() {
                return Ok(());
            }
            state.uri = std::mem::take(&mut state.next_uri);
            state.metadata = std::mem::take(&mut state.next_metadata);
            state.track = state.next_track.take();
            state.session = session;
            state.count_track_start();
            state.clear_next();
            state.decoded_duration_seconds = None;
            state.decoded_format = None;
            state.position_seconds = 0;
            state.status = TransportStatus::Ok;
            state.failure = None;
            Ok(())
        });
    }

    /// The track could not be played; `reason` is shown on the settings page.
    pub fn report_failure(&self, session: u64, reason: String) {
        let applied = self.report_applied(session, |state| {
            state.state = TransportState::Stopped;
            state.status = TransportStatus::ErrorOccurred;
            state.failure = Some(reason.clone());
            state.position_seconds = 0;
        });
        if !applied {
            tracing::warn!(
                session,
                %reason,
                "a track failed but the control point had already moved to another track, so the failure was not reported"
            );
        }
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

        renderer.report_failure(1, "test".to_owned()); // about a.flac
        assert_eq!(renderer.snapshot().state, TransportState::Playing);

        renderer.report_position(2, 42);
        assert_eq!(renderer.snapshot().position_seconds, 42);
        renderer.report_failure(2, "test".to_owned());
        let snapshot = renderer.snapshot();
        assert_eq!(snapshot.state, TransportState::Stopped);
        assert_eq!(snapshot.status, TransportStatus::ErrorOccurred);
    }

    #[test]
    fn next_track_becomes_current_when_the_player_reaches_it() {
        let (player, inbox) = audio::channel();
        let renderer = Renderer::new("test".to_owned(), "Test".to_owned(), player);
        renderer
            .set_uri("http://media/a.flac".to_owned(), String::new())
            .unwrap();
        renderer.play().unwrap();
        renderer
            .set_next_uri("http://media/b.flac".to_owned(), String::new())
            .unwrap();
        assert_eq!(renderer.snapshot().next_uri, "http://media/b.flac");

        let _ = inbox.try_recv(); // Load
        let _ = inbox.try_recv(); // Play
        let next_session = match inbox.try_recv() {
            Ok(Command::LoadNext { session, uri, .. }) => {
                assert_eq!(uri, "http://media/b.flac");
                session
            }
            other => panic!("expected LoadNext, got {other:?}"),
        };

        renderer.report_position(1, 200);
        renderer.report_next_track_started(next_session);
        let snapshot = renderer.snapshot();
        assert_eq!(snapshot.uri, "http://media/b.flac");
        assert_eq!(snapshot.next_uri, "");
        assert_eq!(snapshot.state, TransportState::Playing);
        assert_eq!(snapshot.position_seconds, 0);
        assert_eq!(snapshot.track_count, 2);

        // Reports now belong to the new track; the old one's are stale.
        renderer.report_position(1, 300);
        assert_eq!(renderer.snapshot().position_seconds, 0);
        renderer.report_position(next_session, 5);
        assert_eq!(renderer.snapshot().position_seconds, 5);
    }

    #[test]
    fn track_count_increments_once_per_track_started() {
        let renderer = renderer();
        assert_eq!(renderer.snapshot().track_count, 0);
        renderer
            .set_uri("http://media/a.flac".to_owned(), String::new())
            .unwrap();
        assert_eq!(renderer.snapshot().track_count, 0, "loaded, not started");
        renderer.play().unwrap();
        assert_eq!(renderer.snapshot().track_count, 1);
        renderer.pause().unwrap();
        renderer.play().unwrap();
        assert_eq!(
            renderer.snapshot().track_count,
            1,
            "resume is not a new track"
        );
        renderer.stop();
        renderer.play().unwrap();
        assert_eq!(
            renderer.snapshot().track_count,
            1,
            "replay of the same load"
        );
        renderer
            .set_uri("http://media/b.flac".to_owned(), String::new())
            .unwrap();
        renderer.play().unwrap();
        assert_eq!(renderer.snapshot().track_count, 2);
    }

    #[test]
    fn setting_the_current_track_clears_the_next_one() {
        let renderer = renderer();
        renderer
            .set_uri("http://media/a.flac".to_owned(), String::new())
            .unwrap();
        renderer
            .set_next_uri("http://media/b.flac".to_owned(), String::new())
            .unwrap();
        renderer
            .set_uri("http://media/c.flac".to_owned(), String::new())
            .unwrap();
        assert_eq!(renderer.snapshot().next_uri, "");

        // A switch to the discarded next track is ignored.
        renderer.report_next_track_started(2);
        assert_eq!(renderer.snapshot().uri, "http://media/c.flac");
    }

    #[test]
    fn next_track_can_be_cleared_and_must_be_playable() {
        let (player, inbox) = audio::channel();
        let renderer = Renderer::new("test".to_owned(), "Test".to_owned(), player);
        renderer
            .set_uri("http://media/a.flac".to_owned(), String::new())
            .unwrap();
        assert_eq!(
            renderer.set_next_uri("http://media/b.opus".to_owned(), String::new()),
            Err(TransportError::UnsupportedFormat)
        );
        renderer
            .set_next_uri("http://media/b.flac".to_owned(), String::new())
            .unwrap();
        renderer.set_next_uri(String::new(), String::new()).unwrap();
        assert_eq!(renderer.snapshot().next_uri, "");

        let _ = inbox.try_recv(); // Load
        assert!(matches!(inbox.try_recv(), Ok(Command::LoadNext { .. })));
        assert!(matches!(inbox.try_recv(), Ok(Command::ClearNext)));
    }

    #[test]
    fn dsd_is_rejected_up_front_when_dop_is_off() {
        let renderer = renderer().with_dop(false);
        let by_mime = r#"<DIDL-Lite><item><res protocolInfo="http-get:*:audio/x-dsf:*">http://media/1</res></item></DIDL-Lite>"#;
        for (uri, metadata) in [
            ("http://media/song.dsf", ""),
            ("http://media/song.DFF?id=1", ""),
            ("http://media/1", by_mime),
        ] {
            assert_eq!(
                renderer.set_uri(uri.to_owned(), metadata.to_owned()),
                Err(TransportError::DopNotSupported),
                "{uri}"
            );
            assert_eq!(
                renderer.set_next_uri(uri.to_owned(), metadata.to_owned()),
                Err(TransportError::DopNotSupported),
                "{uri}"
            );
        }
        assert_eq!(renderer.snapshot().state, TransportState::NoMedia);
        renderer
            .set_uri("http://media/song.flac".to_owned(), String::new())
            .unwrap();
    }

    #[test]
    fn dsd_is_accepted_when_dop_is_on() {
        renderer()
            .set_uri("http://media/song.dsf".to_owned(), String::new())
            .unwrap();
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
