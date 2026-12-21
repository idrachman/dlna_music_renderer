//! The output interface shared by all backends, and backend selection.
//! Backends live in `audio::windows` (WASAPI, ASIO), `audio::linux` (ALSA),
//! and `audio::macos` (CoreAudio).
//!
//! Every backend opens the device at the stream's own sample rate and a
//! sample layout with room for every source bit, and writes samples
//! unmodified: no resampling, mixing, dither or volume. If the device
//! cannot do that, opening fails rather than silently converting.

#[cfg(target_os = "linux")]
use super::linux::alsa;
#[cfg(target_os = "macos")]
use super::macos::core_audio;
#[cfg(all(windows, feature = "asio"))]
use super::windows::asio;
#[cfg(windows)]
use super::windows::wasapi;

use anyhow::bail;

use super::format::StreamFormat;
use crate::config::{AudioBackend, AudioConfig};

/// A device that can be named in `[audio] output_device`.
#[derive(Clone, Debug)]
pub struct DeviceInfo {
    /// The exact string to use as `output_device`.
    pub name: String,
    /// The system's default output device.
    pub is_default: bool,
    /// Stereo formats the device accepts without conversion, for backends
    /// that can query this without opening the device; `None` otherwise.
    pub bit_perfect_formats: Option<Vec<RateSupport>>,
}

/// Bit depths a device accepts unconverted at one sample rate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateSupport {
    pub sample_rate: u32,
    pub bits: Vec<u16>,
}

/// The backends built into this executable.
pub fn available_backends() -> Vec<AudioBackend> {
    let mut backends = Vec::new();
    if cfg!(windows) {
        backends.push(AudioBackend::Wasapi);
    }
    if cfg!(all(windows, feature = "asio")) {
        backends.push(AudioBackend::Asio);
    }
    if cfg!(target_os = "linux") {
        backends.push(AudioBackend::Alsa);
    }
    if cfg!(target_os = "macos") {
        backends.push(AudioBackend::CoreAudio);
    }
    backends
}

/// An open output device, held exclusively except by WASAPI in shared mode.
///
/// Not `Send`: some audio APIs tie device handles to the thread that opened
/// them, so a stream lives and dies on the player thread.
pub trait OutputStream {
    /// Human-readable summary for logs, e.g. device, rate and sample layout.
    fn description(&self) -> &str;

    /// Queues interleaved, MSB-aligned samples. Blocks only as long as the
    /// device needs to make room, and returns how many whole frames were
    /// taken (possibly fewer than offered).
    fn write(&mut self, samples: &[i32]) -> anyhow::Result<usize>;

    fn set_paused(&mut self, paused: bool) -> anyhow::Result<()>;

    /// Drops everything queued without playing it (stop, seek).
    fn flush(&mut self) -> anyhow::Result<()>;

    /// Gets the stream ready for audio from a new position. By default what
    /// is queued is dropped; a backend may let it play out instead.
    fn flush_for_seek(&mut self) -> anyhow::Result<()> {
        self.flush()
    }

    /// Blocks until everything queued has been played (end of track).
    fn drain(&mut self) -> anyhow::Result<()>;

    /// Frames written but not yet heard, for an accurate playback position.
    fn delay_frames(&self) -> u64;
}

/// Opens the configured device for `format`.
///
/// Mono streams fall back to stereo with the channel duplicated when the
/// device has no mono mode; duplicating keeps each channel bit-exact.
pub fn open(config: &AudioConfig, format: StreamFormat) -> anyhow::Result<Box<dyn OutputStream>> {
    match open_backend(config, format) {
        Ok(stream) => Ok(stream),
        Err(mono_error) if format.channels == 1 => {
            let stereo = StreamFormat {
                channels: 2,
                ..format
            };
            match open_backend(config, stereo) {
                Ok(inner) => Ok(Box::new(MonoToStereo {
                    inner,
                    scratch: Vec::new(),
                })),
                Err(_) => Err(mono_error),
            }
        }
        Err(error) => Err(error),
    }
}

fn open_backend(
    config: &AudioConfig,
    format: StreamFormat,
) -> anyhow::Result<Box<dyn OutputStream>> {
    let device = config.output_device.as_deref();
    match config.backend {
        AudioBackend::Wasapi => {
            #[cfg(windows)]
            {
                wasapi::open(device, format, config.exclusive)
            }
            #[cfg(not(windows))]
            {
                let _ = (device, format);
                bail!("WASAPI output is only available on Windows")
            }
        }
        AudioBackend::Asio => {
            #[cfg(all(windows, feature = "asio"))]
            {
                asio::open(device, format)
            }
            #[cfg(not(all(windows, feature = "asio")))]
            {
                let _ = (device, format);
                bail!("ASIO output is not built in; on Windows, rebuild with `--features asio`")
            }
        }
        AudioBackend::Alsa => {
            #[cfg(target_os = "linux")]
            {
                alsa::open(device, format)
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (device, format);
                bail!("ALSA output is only available on Linux")
            }
        }
        AudioBackend::CoreAudio => {
            #[cfg(target_os = "macos")]
            {
                core_audio::open(device, format)
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (device, format);
                bail!("CoreAudio output is only available on macOS")
            }
        }
    }
}

/// Devices that can be used as `[audio] output_device` for `backend`.
pub fn list_devices(backend: AudioBackend) -> anyhow::Result<Vec<DeviceInfo>> {
    match backend {
        AudioBackend::Wasapi => {
            #[cfg(windows)]
            {
                wasapi::list_devices()
            }
            #[cfg(not(windows))]
            {
                bail!("WASAPI output is only available on Windows")
            }
        }
        AudioBackend::Asio => {
            #[cfg(all(windows, feature = "asio"))]
            {
                asio::list_devices()
            }
            #[cfg(not(all(windows, feature = "asio")))]
            {
                bail!("ASIO output is not built in; on Windows, rebuild with `--features asio`")
            }
        }
        AudioBackend::Alsa => {
            #[cfg(target_os = "linux")]
            {
                alsa::list_devices()
            }
            #[cfg(not(target_os = "linux"))]
            {
                bail!("ALSA output is only available on Linux")
            }
        }
        AudioBackend::CoreAudio => {
            #[cfg(target_os = "macos")]
            {
                core_audio::list_devices()
            }
            #[cfg(not(target_os = "macos"))]
            {
                bail!("CoreAudio output is only available on macOS")
            }
        }
    }
}

/// Plays a mono stream on a stereo device by sending each sample to both channels.
struct MonoToStereo {
    inner: Box<dyn OutputStream>,
    scratch: Vec<i32>,
}

impl OutputStream for MonoToStereo {
    fn description(&self) -> &str {
        self.inner.description()
    }

    fn write(&mut self, samples: &[i32]) -> anyhow::Result<usize> {
        self.scratch.clear();
        self.scratch.extend(samples.iter().flat_map(|&s| [s, s]));
        self.inner.write(&self.scratch)
    }

    fn set_paused(&mut self, paused: bool) -> anyhow::Result<()> {
        self.inner.set_paused(paused)
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        self.inner.flush()
    }

    fn drain(&mut self) -> anyhow::Result<()> {
        self.inner.drain()
    }

    fn delay_frames(&self) -> u64 {
        self.inner.delay_frames()
    }
}
