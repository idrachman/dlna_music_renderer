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

use anyhow::{Context, bail};
use tracing::{error, info};

use super::{
    decoder::TrackDecoder,
    format::StreamFormat,
    output::{self, OutputStream},
    source::HttpSource,
};
use crate::{config::AudioConfig, renderer::Renderer};

/// How often the playback position is reported while playing.
const POSITION_INTERVAL: Duration = Duration::from_millis(250);
const MAX_SUPPORTED_CHANNELS: u16 = 2;

fn ensure_supported_channels(format: StreamFormat) -> anyhow::Result<()> {
    if format.channels > MAX_SUPPORTED_CHANNELS {
        bail!(
            "unsupported channel count: {} channels; at most {} channels are supported",
            format.channels,
            MAX_SUPPORTED_CHANNELS
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ensure_supported_channels;
    use crate::audio::format::StreamFormat;

    #[test]
    fn rejects_streams_with_more_than_two_channels() {
        let format = StreamFormat {
            sample_rate: 44_100,
            channels: 6,
            bits_per_sample: 24,
        };
        let error = ensure_supported_channels(format).unwrap_err();
        assert!(error.to_string().contains("unsupported channel count: 6"));
    }

    #[test]
    fn allows_mono_and_stereo_streams() {
        for channels in [1, 2] {
            ensure_supported_channels(StreamFormat {
                sample_rate: 44_100,
                channels,
                bits_per_sample: 24,
            })
            .unwrap();
        }
    }
}

#[derive(Debug)]
pub enum Command {
    /// A new track was set. Stops whatever is playing.
    Load {
        session: u64,
        uri: String,
        mime_type: Option<String>,
    },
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
}

struct Player {
    config: AudioConfig,
    renderer: Arc<Renderer>,
    track: Option<Track>,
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
                self.close();
                self.track = Some(Track {
                    session,
                    uri,
                    mime_type,
                });
            }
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
            Command::Stop => self.close(),
            Command::Seek(seconds) => match self.playback.as_mut() {
                Some(playback) => {
                    let result = playback
                        .output
                        .flush()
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
        match self.open(track) {
            Ok(playback) => {
                self.playback = Some(playback);
                self.state = State::Playing;
                self.last_report = Instant::now();
            }
            Err(error) => {
                self.track_failed(session, &error);
            }
        }
    }

    fn open(&self, track: &Track) -> anyhow::Result<Playback> {
        let source = HttpSource::open(&track.uri)?;
        let mut decoder =
            TrackDecoder::open(Box::new(source), track.mime_type.as_deref(), &track.uri)?;
        if let Some(duration) = decoder.duration_seconds() {
            self.renderer.report_duration(track.session, duration);
        }
        let origin_seconds = if self.start_at_seconds > 0 {
            decoder.seek(self.start_at_seconds)?
        } else {
            0
        };
        let format = decoder.format();
        ensure_supported_channels(format)?;
        let output = output::open(&self.config, format).context("opening the audio device")?;
        info!(uri = %track.uri, output = output.description(), "playing");
        Ok(Playback {
            decoder,
            output,
            format,
            origin_seconds,
            frames_written: 0,
            pending: Vec::new(),
            pending_offset: 0,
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
                Ok(None) => return self.finish(),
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
            Err(error) => return self.fail(error),
        }

        if self.last_report.elapsed() >= POSITION_INTERVAL {
            self.last_report = Instant::now();
            let heard = playback
                .frames_written
                .saturating_sub(playback.output.delay_frames());
            let seconds = playback.origin_seconds + heard / u64::from(playback.format.sample_rate);
            self.renderer.report_position(self.session(), seconds);
        }
    }

    /// End of track: let the device play out, then tell the control point.
    fn finish(&mut self) {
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
        error!("playback failed: {error:#}");
        self.state = State::Stopped;
        self.start_at_seconds = 0;
        self.renderer.report_failure(session);
    }

    /// Stops playback and releases the device, so other applications can
    /// use it while nothing is playing.
    fn close(&mut self) {
        if let Some(mut playback) = self.playback.take() {
            let _ = playback.output.flush();
        }
        self.state = State::Stopped;
        self.start_at_seconds = 0;
    }
}
