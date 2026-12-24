//! The playback thread: receives transport commands, pulls audio through
//! source → decoder → output, and reports progress to the renderer.

use std::{
    sync::{
        Arc,
        mpsc::{self, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow, bail};
use tracing::{error, info, warn};

use super::{
    decoder::TrackDecoder,
    failure::{self, PlaybackError},
    format::StreamFormat,
    output::{self, OutputStream},
    source::HttpSource,
};
use crate::{config::AudioConfig, renderer::Renderer};

/// How often the playback position is reported while playing.
const POSITION_INTERVAL: Duration = Duration::from_millis(250);
const MAX_SUPPORTED_CHANNELS: u16 = 2;
/// The next track is opened this long before the current one ends: early
/// enough to be buffered and probed in time, late enough not to hold a
/// second connection open for the whole track.
const PRELOAD_LEAD_SECONDS: u64 = 30;

fn ensure_supported_channels(format: StreamFormat) -> anyhow::Result<()> {
    if format.channels > MAX_SUPPORTED_CHANNELS {
        bail!(PlaybackError::UnsupportedFile {
            reason: format!(
                "unsupported channel count: {} channels; at most {} channels are supported",
                format.channels, MAX_SUPPORTED_CHANNELS
            )
        });
    }
    Ok(())
}

/// Refuses a DSD track when DoP is turned off: DoP is the only way DSD is
/// sent, and a DAC that does not understand it plays noise.
fn ensure_dop_allowed(format: StreamFormat, dop_enabled: bool) -> anyhow::Result<()> {
    if format.dop && !dop_enabled {
        bail!(PlaybackError::DopDisabled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ensure_dop_allowed, ensure_supported_channels};
    use crate::audio::{failure, format::StreamFormat};

    #[test]
    fn dsd_is_refused_with_a_reason_when_dop_is_off() {
        let dsd = StreamFormat {
            dop: true,
            ..StreamFormat::pcm(176_400, 2, 24)
        };
        let error = ensure_dop_allowed(dsd, false).unwrap_err();
        assert_eq!(
            failure::describe(&error),
            "DSD as DoP not supported: DSD over PCM (DoP) is turned off under Audio output, \
             or WASAPI Exclusive mode is off"
        );
    }

    #[test]
    fn dop_setting_allows_dsd_when_on_and_never_blocks_pcm() {
        let pcm = StreamFormat::pcm(176_400, 2, 24);
        ensure_dop_allowed(StreamFormat { dop: true, ..pcm }, true).unwrap();
        ensure_dop_allowed(pcm, false).unwrap();
    }

    #[test]
    fn rejects_streams_with_more_than_two_channels() {
        let format = StreamFormat::pcm(44_100, 6, 24);
        let error = ensure_supported_channels(format).unwrap_err();
        assert!(error.to_string().contains("unsupported channel count: 6"));
    }

    #[test]
    fn allows_mono_and_stereo_streams() {
        for channels in [1, 2] {
            ensure_supported_channels(StreamFormat::pcm(44_100, channels, 24)).unwrap();
        }
    }
}

#[derive(Debug)]
pub enum Command {
    /// A new track was set. Stops whatever is playing and forgets the next track.
    Load {
        session: u64,
        uri: String,
        mime_type: Option<String>,
    },
    /// The track to play when the current one ends, replacing any earlier one.
    LoadNext {
        session: u64,
        uri: String,
        mime_type: Option<String>,
    },
    ClearNext,
    Play,
    Pause,
    Stop,
    Seek(u64),
    Shutdown,
}

/// Sends commands to the player thread. Cheap to clone.
#[derive(Clone, Debug)]
pub struct PlayerHandle {
    sender: Option<mpsc::Sender<Command>>,
}

impl PlayerHandle {
    /// A handle connected to nothing, for tests that need no audio.
    #[cfg(test)]
    pub fn detached() -> Self {
        Self { sender: None }
    }

    pub fn send(&self, command: Command) {
        if let Some(sender) = &self.sender {
            // A closed channel means the player has shut down; nothing to do.
            let _ = sender.send(command);
        }
    }
}

pub type PlayerInbox = mpsc::Receiver<Command>;

pub fn channel() -> (PlayerHandle, PlayerInbox) {
    let (sender, inbox) = mpsc::channel();
    (
        PlayerHandle {
            sender: Some(sender),
        },
        inbox,
    )
}

pub fn spawn(
    inbox: PlayerInbox,
    config: AudioConfig,
    renderer: Arc<Renderer>,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("player".into())
        .spawn(move || Player::new(config, renderer).run(&inbox))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Stopped,
    Playing,
    Paused,
}

struct Track {
    session: u64,
    uri: String,
    mime_type: Option<String>,
}

/// A track that is open and flowing to the device.
struct Playback {
    decoder: TrackDecoder,
    output: Box<dyn OutputStream>,
    format: StreamFormat,
    /// Position the decoder started from (0, or the last seek target).
    origin_seconds: u64,
    /// Frames handed to the output since `origin_seconds`.
    frames_written: u64,
    /// The decoded block being written, and how much of it is done.
    pending: Vec<i32>,
    pending_offset: usize,
    /// When the device was opened and when it was last seeked, to say in the
    /// log what led up to a failed write.
    opened_at: Instant,
    seeked_at: Option<Instant>,
}

impl Playback {
    /// Whether the end of the track is close enough to open the next one.
    /// Always true when the length is unknown.
    fn near_end(&self) -> bool {
        let Some(duration) = self.decoder.duration_seconds() else {
            return true;
        };
        let played = self.origin_seconds + self.frames_written / u64::from(self.format.sample_rate);
        played + PRELOAD_LEAD_SECONDS >= duration
    }
}

/// The track queued to follow the current one.
struct NextTrack {
    track: Track,
    preload: Preload,
}

/// The next track, opened ahead of time on another thread so that switching
/// to it never keeps the device waiting on the network.
enum Preload {
    NotStarted,
    Opening(mpsc::Receiver<anyhow::Result<TrackDecoder>>),
    Ready(TrackDecoder),
    Failed,
}

impl Preload {
    fn start(track: &Track) -> Self {
        let (sender, receiver) = mpsc::channel();
        let uri = track.uri.clone();
        let mime_type = track.mime_type.clone();
        let spawned = thread::Builder::new()
            .name("preload".into())
            .spawn(move || {
                // The receiver is gone if the next track changed meanwhile.
                let _ = sender.send(open_decoder(&uri, mime_type.as_deref()));
            });
        match spawned {
            Ok(_) => Self::Opening(receiver),
            Err(error) => {
                warn!(%error, "could not start opening the next track");
                Self::Failed
            }
        }
    }
}

/// Where in playing a track `error` happened, in plain words for the log.
fn failure_stage(error: &anyhow::Error) -> &'static str {
    match error.downcast_ref::<PlaybackError>() {
        Some(PlaybackError::MediaServer { .. }) => "contacting the media server",
        Some(PlaybackError::UnsupportedFile { .. }) => "reading the file",
        Some(PlaybackError::DopDisabled) => "checking the format against the settings",
        Some(_) => "opening the audio device",
        None => {
            let text = format!("{error:#}");
            if text.contains("opening the audio device") {
                "opening the audio device"
            } else if text.contains("seeking") {
                "seeking"
            } else if text.contains("pausing") || text.contains("resuming") {
                "pausing or resuming"
            } else if text.contains("writing") {
                "writing to the audio device"
            } else {
                "decoding or streaming"
            }
        }
    }
}

fn open_decoder(uri: &str, mime_type: Option<&str>) -> anyhow::Result<TrackDecoder> {
    // The reason carries the whole original message, for the log too.
    let source = HttpSource::open(uri).map_err(|error| {
        anyhow!(PlaybackError::MediaServer {
            reason: format!("{error:#}")
        })
    })?;
    TrackDecoder::open(Box::new(source), mime_type, uri).map_err(|error| {
        anyhow!(PlaybackError::UnsupportedFile {
            reason: format!("{error:#}")
        })
    })
}

struct Player {
    config: AudioConfig,
    renderer: Arc<Renderer>,
    track: Option<Track>,
    next: Option<NextTrack>,
    playback: Option<Playback>,
    state: State,
    /// Where the next Play starts, set by a Seek while stopped.
    start_at_seconds: u64,
    last_report: Instant,
}

impl Player {
    fn new(config: AudioConfig, renderer: Arc<Renderer>) -> Self {
        Self {
            config,
            renderer,
            track: None,
            next: None,
            playback: None,
            state: State::Stopped,
            start_at_seconds: 0,
            last_report: Instant::now(),
        }
    }

    fn run(mut self, inbox: &PlayerInbox) {
        loop {
            // While playing, poll for commands between blocks of audio;
            // otherwise sleep until one arrives.
            let command = if self.state == State::Playing {
                match inbox.try_recv() {
                    Ok(command) => Some(command),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else {
                match inbox.recv() {
                    Ok(command) => Some(command),
                    Err(_) => return,
                }
            };

            match command {
                Some(Command::Shutdown) => return,
                Some(command) => self.handle(command),
                None => self.pump(),
            }
        }
    }

    fn session(&self) -> u64 {
        self.track.as_ref().map_or(0, |track| track.session)
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Load {
                session,
                uri,
                mime_type,
            } => {
                info!(%uri, session, "new track set by the control point");
                self.close();
                self.next = None;
                self.track = Some(Track {
                    session,
                    uri,
                    mime_type,
                });
            }
            Command::LoadNext {
                session,
                uri,
                mime_type,
            } => {
                info!(%uri, session, "next track set by the control point");
                self.next = Some(NextTrack {
                    track: Track {
                        session,
                        uri,
                        mime_type,
                    },
                    preload: Preload::NotStarted,
                });
            }
            Command::ClearNext => self.next = None,
            Command::Play => match self.state {
                State::Playing => {}
                State::Paused => match self.playback.as_mut() {
                    Some(playback) => match playback.output.set_paused(false) {
                        Ok(()) => self.state = State::Playing,
                        Err(error) => self.fail(error.context("resuming")),
                    },
                    None => self.start(),
                },
                State::Stopped => self.start(),
            },
            Command::Pause => {
                if self.state == State::Playing {
                    if let Some(playback) = self.playback.as_mut()
                        && let Err(error) = playback.output.set_paused(true)
                    {
                        return self.fail(error.context("pausing"));
                    }
                    self.state = State::Paused;
                }
            }
            Command::Stop => {
                info!(session = self.session(), "stopped by the control point");
                self.close();
            }
            Command::Seek(seconds) => match self.playback.as_mut() {
                Some(playback) => {
                    info!(seconds, "seeking");
                    playback.seeked_at = Some(Instant::now());
                    let result = playback
                        .output
                        .flush_for_seek()
                        .and_then(|()| playback.decoder.seek(seconds));
                    match result {
                        Ok(position) => {
                            playback.origin_seconds = position;
                            playback.frames_written = 0;
                            playback.pending.clear();
                            playback.pending_offset = 0;
                        }
                        Err(error) => self.fail(error.context("seeking")),
                    }
                }
                None => self.start_at_seconds = seconds,
            },
            Command::Shutdown => unreachable!("handled in run"),
        }
    }

    /// Opens the current track and the output device, then starts playing.
    fn start(&mut self) {
        let Some(track) = &self.track else { return };
        let session = track.session;
        match open_decoder(&track.uri, track.mime_type.as_deref()) {
            Ok(decoder) => self.begin(session, decoder),
            Err(error) => self.track_failed(session, &error),
        }
    }

    /// Opens the output device for the current track's `decoder` and starts playing.
    fn begin(&mut self, session: u64, decoder: TrackDecoder) {
        match self.open_output(session, decoder) {
            Ok(playback) => {
                self.playback = Some(playback);
                self.state = State::Playing;
                self.last_report = Instant::now();
            }
            Err(error) => self.track_failed(session, &error),
        }
    }

    fn open_output(&self, session: u64, mut decoder: TrackDecoder) -> anyhow::Result<Playback> {
        if let Some(duration) = decoder.duration_seconds() {
            self.renderer.report_duration(session, duration);
        }
        self.renderer.report_format(session, decoder.description());
        let origin_seconds = if self.start_at_seconds > 0 {
            decoder.seek(self.start_at_seconds)?
        } else {
            0
        };
        let format = decoder.format();
        ensure_supported_channels(format)?;
        ensure_dop_allowed(format, self.config.dop_enabled())?;
        let output = output::open(&self.config, format).context("opening the audio device")?;
        let uri = self.track.as_ref().map_or("", |track| track.uri.as_str());
        info!(%uri, output = output.description(), "playing");
        info!("{}", self.config.dop_status());
        info!("{}", self.config.exclusive_status());
        Ok(Playback {
            decoder,
            output,
            format,
            origin_seconds,
            frames_written: 0,
            pending: Vec::new(),
            pending_offset: 0,
            opened_at: Instant::now(),
            seeked_at: None,
        })
    }

    /// Moves one block of audio towards the device.
    fn pump(&mut self) {
        let Some(playback) = self.playback.as_mut() else {
            self.state = State::Stopped;
            return;
        };

        if playback.pending_offset >= playback.pending.len() {
            match playback.decoder.next_block() {
                Ok(Some(block)) => {
                    playback.pending.clear();
                    playback.pending.extend_from_slice(block);
                    playback.pending_offset = 0;
                }
                Ok(None) => return self.advance(),
                Err(error) => return self.fail(error),
            }
        }

        match playback
            .output
            .write(&playback.pending[playback.pending_offset..])
        {
            Ok(frames) => {
                playback.pending_offset += frames * usize::from(playback.format.channels);
                playback.frames_written += frames as u64;
            }
            Err(error) => {
                warn!(
                    since_open = ?playback.opened_at.elapsed(),
                    since_seek = ?playback.seeked_at.map(|at| at.elapsed()),
                    frames_since_open_or_seek = playback.frames_written,
                    "writing to the audio device failed"
                );
                return self.fail(error);
            }
        }

        if self.last_report.elapsed() >= POSITION_INTERVAL {
            self.last_report = Instant::now();
            let heard = playback
                .frames_written
                .saturating_sub(playback.output.delay_frames());
            let seconds = playback.origin_seconds + heard / u64::from(playback.format.sample_rate);
            self.renderer.report_position(self.session(), seconds);
        }

        self.preload_next();
    }

    /// Starts opening the next track once the current one nears its end,
    /// and collects the result when it is ready.
    fn preload_next(&mut self) {
        let Some(next) = self.next.as_mut() else {
            return;
        };
        let update = match &next.preload {
            Preload::NotStarted => self
                .playback
                .as_ref()
                .filter(|playback| playback.near_end())
                .map(|_| Preload::start(&next.track)),
            Preload::Opening(receiver) => match receiver.try_recv() {
                Ok(Ok(decoder)) => Some(Preload::Ready(decoder)),
                Ok(Err(error)) => {
                    warn!(
                        uri = %next.track.uri,
                        "could not open the next track ahead of time, so it will be opened when the current track ends and there may be a gap: {error:#}"
                    );
                    Some(Preload::Failed)
                }
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    warn!(
                        uri = %next.track.uri,
                        "the task opening the next track ahead of time ended without a result, so it will be opened when the current track ends"
                    );
                    Some(Preload::Failed)
                }
            },
            Preload::Ready(_) | Preload::Failed => None,
        };
        if let Some(preload) = update {
            next.preload = preload;
        }
    }

    /// The current track's audio has all been queued. Carries on into the
    /// next track if one is set, otherwise finishes.
    fn advance(&mut self) {
        let Some(next) = self.next.take() else {
            return self.finish();
        };
        let next_uri = next.track.uri.clone();
        let decoder = match next.preload {
            Preload::Ready(decoder) => Some(decoder),
            // Waiting for it is still quicker than starting again.
            Preload::Opening(receiver) => {
                warn!(
                    uri = %next_uri,
                    "the next track was still being opened when the current one ended, so playback waits for it and there may be a gap"
                );
                match receiver.recv() {
                    Ok(Ok(decoder)) => Some(decoder),
                    Ok(Err(error)) => {
                        warn!(uri = %next_uri, "could not open the next track: {error:#}");
                        None
                    }
                    Err(_) => None,
                }
            }
            Preload::NotStarted => {
                warn!(
                    uri = %next_uri,
                    "the next track was not opened ahead of time, so it is opened now and there may be a gap"
                );
                None
            }
            Preload::Failed => {
                warn!(
                    uri = %next_uri,
                    "the next track could not be opened ahead of time, so it is opened again now and there may be a gap"
                );
                None
            }
        };
        let session = next.track.session;
        self.track = Some(next.track);
        self.start_at_seconds = 0;
        self.renderer.report_next_track_started(session);

        match (decoder, self.playback.as_mut()) {
            (Some(mut decoder), Some(playback)) if decoder.format() == playback.format => {
                // Same format: the device keeps running and the new track's
                // first sample follows the old track's last one. (A DoP
                // stream never matches PCM, as the format records which it is.)
                decoder.continue_after(&playback.decoder);
                if let Some(duration) = decoder.duration_seconds() {
                    self.renderer.report_duration(session, duration);
                }
                self.renderer.report_format(session, decoder.description());
                playback.decoder = decoder;
                playback.origin_seconds = 0;
                // The old track's tail still in the device counts against
                // this, so the position stays at 0 until it has played.
                playback.frames_written = 0;
                let uri = self.track.as_ref().map_or("", |track| track.uri.as_str());
                info!(%uri, "playing gaplessly");
            }
            (decoder, current) => {
                if let (Some(decoder), Some(playback)) = (decoder.as_ref(), current) {
                    info!(
                        from = %playback.format,
                        to = %decoder.format(),
                        "the next track has a different audio format, so the device is reopened"
                    );
                }
                // A new format needs the device reopened, so the old track
                // plays out first; this is the only gap.
                if let Some(mut playback) = self.playback.take()
                    && let Err(error) = playback.output.drain()
                {
                    error!(%error, "audio device failed while finishing the track");
                }
                match decoder {
                    Some(decoder) => self.begin(session, decoder),
                    None => self.start(),
                }
            }
        }
    }

    /// End of track: let the device play out, then tell the control point.
    fn finish(&mut self) {
        if let Some(playback) = self.playback.as_ref() {
            let played = playback.origin_seconds
                + playback.frames_written / u64::from(playback.format.sample_rate);
            info!(
                session = self.session(),
                played_seconds = played,
                duration_seconds = ?playback.decoder.duration_seconds(),
                "track played to its end, reporting STOPPED"
            );
        }
        if let Some(mut playback) = self.playback.take()
            && let Err(error) = playback.output.drain()
        {
            error!(%error, "audio device failed while finishing the track");
        }
        self.state = State::Stopped;
        self.start_at_seconds = 0;
        self.renderer.report_track_ended(self.session());
    }

    fn fail(&mut self, error: anyhow::Error) {
        let session = self.session();
        self.close();
        self.track_failed(session, &error);
    }

    fn track_failed(&mut self, session: u64, error: &anyhow::Error) {
        let uri = self.track.as_ref().map_or("", |track| track.uri.as_str());
        error!(
            %uri,
            session,
            stage = failure_stage(error),
            "playback failed: {error:#}"
        );
        self.state = State::Stopped;
        self.start_at_seconds = 0;
        self.renderer
            .report_failure(session, failure::describe(error));
    }

    /// Stops playback and releases the device, so other applications can
    /// use it while nothing is playing. A preloaded next track is dropped
    /// too, closing its connection; it is opened again when needed.
    fn close(&mut self) {
        if let Some(mut playback) = self.playback.take() {
            let _ = playback.output.flush();
        }
        if let Some(next) = self.next.as_mut() {
            next.preload = Preload::NotStarted;
        }
        self.state = State::Stopped;
        self.start_at_seconds = 0;
    }
}
