//! ASIO (Windows, `--features asio`): the driver's own buffers, bypassing
//! the Windows audio engine entirely.
//!
//! ASIO is callback-driven, so samples are queued and the driver's callback
//! takes them. The callback never blocks: it uses `try_lock` and plays
//! silence in the rare case the queue is momentarily busy.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow, bail};
use cpal::{
    I24, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use tracing::{error, info};

use crate::audio::failure::PlaybackError;
use crate::audio::format::StreamFormat;
use crate::audio::output::{DeviceInfo, OutputStream};

/// How much audio may be queued ahead of the driver.
const QUEUE_SECONDS: f64 = 0.5;
const WRITE_POLL: Duration = Duration::from_millis(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

fn host() -> anyhow::Result<cpal::Host> {
    cpal::host_from_id(cpal::HostId::Asio).context("the ASIO host is unavailable")
}

/// Takes one extra Winsock reference that is never released.
///
/// Some ASIO drivers (the JPLAY driver, for one) call `WSAStartup` once per
/// process but `WSACleanup` every time they are released. Enumerating the
/// drivers loads and releases each one, so the process's Winsock reference
/// count falls to zero and every socket, including the web server's
/// listener, stops working. Call this before each driver load: a spare
/// reference absorbs the extra cleanup, and an unused one costs nothing.
fn reserve_winsock() {
    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAStartup(version_requested: u16, wsa_data: *mut u64) -> i32;
    }
    // Room for WSADATA (408 bytes on x64), pointer-aligned.
    let mut wsa_data = [0u64; 64];
    // SAFETY: `wsa_data` is writable and larger than WSADATA.
    let result = unsafe { WSAStartup(0x0202, wsa_data.as_mut_ptr()) };
    if result != 0 {
        error!(code = result, "WSAStartup failed");
    }
}

/// `host.output_devices()`, with a Winsock reference reserved before each
/// driver it loads. See [`reserve_winsock`].
fn output_devices(host: &cpal::Host) -> anyhow::Result<impl Iterator<Item = cpal::Device>> {
    reserve_winsock();
    let mut devices = host.output_devices()?;
    Ok(std::iter::from_fn(move || {
        reserve_winsock();
        devices.next()
    }))
}

/// Installed ASIO drivers. Formats are not probed: querying an ASIO driver
/// loads it, and most drivers allow only one client at a time.
pub fn list_devices() -> anyhow::Result<Vec<DeviceInfo>> {
    let host = host()?;
    let mut devices: Vec<DeviceInfo> = output_devices(&host)?
        .filter_map(|device| device.description().ok())
        .map(|description| DeviceInfo {
            is_default: false,
            name: description.name().to_owned(),
            bit_perfect_formats: None,
        })
        .collect();
    // ASIO has no default driver; like cpal, treat the first one as the default.
    if let Some(first) = devices.first_mut() {
        first.is_default = true;
    }
    Ok(devices)
}

struct Queue {
    samples: Mutex<VecDeque<i32>>,
    failed: AtomicBool,
    /// While set, the callback plays silence and leaves the queue alone.
    ///
    /// cpal's own `Stream::pause` cannot be used for this: it leaves the
    /// driver running and makes the callback return without writing, so the
    /// driver replays its last buffers and the audio sounds stuck.
    paused: AtomicBool,
}

impl Queue {
    /// Fills one driver buffer: queued samples while playing, silence while
    /// paused, when the queue runs dry or when it is momentarily busy.
    fn fill<T: SizedSample>(&self, out: &mut [T], convert: fn(i32) -> T) {
        if self.paused.load(Ordering::Acquire) {
            return out.fill(T::EQUILIBRIUM);
        }
        match self.samples.try_lock() {
            Ok(mut samples) => {
                for slot in out.iter_mut() {
                    *slot = samples.pop_front().map_or(T::EQUILIBRIUM, convert);
                }
            }
            Err(_) => out.fill(T::EQUILIBRIUM),
        }
    }
}

pub fn open(
    device_name: Option<&str>,
    format: StreamFormat,
) -> anyhow::Result<Box<dyn OutputStream>> {
    let host = host()?;
    let mut devices = output_devices(&host)?;
    let device = match device_name {
        Some(name) => devices
            .find(|device| device.description().is_ok_and(|d| d.name() == name))
            .ok_or_else(|| {
                anyhow!(PlaybackError::DeviceNotFound {
                    device: format!("ASIO driver {name:?}")
                })
            })?,
        // ASIO has no default driver; like cpal, use the first one.
        None => devices.next().ok_or_else(|| {
            anyhow!(PlaybackError::DeviceNotFound {
                device: "An ASIO driver".to_owned()
            })
        })?,
    };
    drop(devices);
    let device_label = device
        .description()
        .map(|d| d.name().to_owned())
        .unwrap_or_else(|_| "ASIO driver".into());

    // Check channels and rate separately, so the reason can be named.
    let ranges: Vec<_> = device
        .supported_output_configs()?
        .filter(|range| range.channels() == format.channels)
        .collect();
    if ranges.is_empty() {
        return Err(anyhow!(PlaybackError::ChannelsNotSupported {
            device: device_label,
            channels: format.channels,
        }));
    }
    let rate_supported = ranges.iter().any(|range| {
        (range.min_sample_rate()..=range.max_sample_rate()).contains(&format.sample_rate)
    });
    if !rate_supported {
        let highest = ranges.iter().map(|range| range.max_sample_rate()).max();
        return Err(anyhow!(PlaybackError::RateNotSupported {
            device: device_label.clone(),
            format,
            highest,
        }))
        .with_context(|| format!("{device_label} cannot play {format} without conversion"));
    }

    // ASIO drivers have one native sample type; check it holds every bit.
    let sample_format = device.default_output_config()?.sample_format();
    let lossless = match sample_format {
        SampleFormat::I16 => format.bits_per_sample <= 16,
        SampleFormat::I24 => format.bits_per_sample <= 24,
        SampleFormat::I32 => true,
        // f32 holds integers of up to 24 bits exactly.
        SampleFormat::F32 => format.bits_per_sample <= 24,
        _ => false,
    };
    if !lossless {
        let highest = match sample_format {
            SampleFormat::I16 => Some(16),
            SampleFormat::I24 | SampleFormat::F32 => Some(24),
            _ => None,
        };
        return Err(anyhow!(PlaybackError::BitDepthNotSupported {
            device: device_label.clone(),
            format,
            highest,
        }))
        .with_context(|| {
            format!(
                "{device_label} uses {sample_format} samples, which cannot carry {}-bit audio unchanged",
                format.bits_per_sample
            )
        });
    }

    let config = StreamConfig {
        channels: format.channels,
        sample_rate: format.sample_rate,
        buffer_size: cpal::BufferSize::Default,
    };
    let queue = Arc::new(Queue {
        samples: Mutex::new(VecDeque::new()),
        failed: AtomicBool::new(false),
        paused: AtomicBool::new(false),
    });
    let stream = match sample_format {
        SampleFormat::I16 => build::<i16>(&device, config, &queue, |s| (s >> 16) as i16),
        SampleFormat::I24 => build::<I24>(&device, config, &queue, |s| I24::new_unchecked(s >> 8)),
        SampleFormat::I32 => build::<i32>(&device, config, &queue, |s| s),
        SampleFormat::F32 => build::<f32>(&device, config, &queue, |s| s as f32 / 2_147_483_648.0),
        _ => unreachable!("rejected above"),
    }
    .with_context(|| format!("opening {device_label}"))?;
    stream.play()?;

    let description = format!("ASIO: {device_label}, {format}, sent as {sample_format}");
    info!("{description}");
    let capacity =
        (f64::from(format.sample_rate) * QUEUE_SECONDS) as usize * usize::from(format.channels);

    Ok(Box::new(AsioStream {
        _stream: stream,
        queue,
        channels: usize::from(format.channels),
        capacity,
        description,
    }))
}

/// Builds the driver callback for sample type `T`. `convert` maps an
/// MSB-aligned sample to `T`; it is only ever lossless (checked above).
fn build<T: SizedSample + Send + 'static>(
    device: &cpal::Device,
    config: StreamConfig,
    queue: &Arc<Queue>,
    convert: fn(i32) -> T,
) -> anyhow::Result<Stream> {
    let source = Arc::clone(queue);
    let errors = Arc::clone(queue);
    // Building the stream loads the driver again.
    reserve_winsock();
    let stream = device.build_output_stream(
        config,
        move |out: &mut [T], _| source.fill(out, convert),
        move |stream_error| {
            error!(%stream_error, "ASIO stream error");
            errors.failed.store(true, Ordering::Relaxed);
        },
        None,
    )?;
    Ok(stream)
}

struct AsioStream {
    /// Kept only so the driver stays open; dropping it stops the driver.
    _stream: Stream,
    queue: Arc<Queue>,
    channels: usize,
    /// Maximum queued samples.
    capacity: usize,
    description: String,
}

impl AsioStream {
    fn queued(&self) -> usize {
        self.queue.samples.lock().map(|q| q.len()).unwrap_or(0)
    }

    fn check_failed(&self) -> anyhow::Result<()> {
        if self.queue.failed.load(Ordering::Relaxed) {
            bail!("the ASIO driver reported an error");
        }
        Ok(())
    }
}

impl OutputStream for AsioStream {
    fn description(&self) -> &str {
        &self.description
    }

    fn write(&mut self, samples: &[i32]) -> anyhow::Result<usize> {
        let started = Instant::now();
        loop {
            self.check_failed()?;
            {
                let mut queue = self.queue.samples.lock().expect("ASIO queue poisoned");
                let room_frames = self.capacity.saturating_sub(queue.len()) / self.channels;
                let frames = room_frames.min(samples.len() / self.channels);
                if frames > 0 {
                    queue.extend(&samples[..frames * self.channels]);
                    return Ok(frames);
                }
            }
            if started.elapsed() > WRITE_TIMEOUT {
                bail!("the ASIO driver stopped consuming audio");
            }
            thread::sleep(WRITE_POLL);
        }
    }

    fn set_paused(&mut self, paused: bool) -> anyhow::Result<()> {
        // The driver keeps running and is fed silence; see `Queue::paused`.
        self.check_failed()?;
        self.queue.paused.store(paused, Ordering::Release);
        Ok(())
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        self.queue
            .samples
            .lock()
            .expect("ASIO queue poisoned")
            .clear();
        Ok(())
    }

    fn drain(&mut self) -> anyhow::Result<()> {
        let started = Instant::now();
        while self.queued() > 0 {
            self.check_failed()?;
            if started.elapsed() > WRITE_TIMEOUT {
                bail!("the ASIO driver stopped consuming audio");
            }
            thread::sleep(WRITE_POLL);
        }
        // The last samples are in the driver's buffer; give it time to play them.
        thread::sleep(Duration::from_millis(100));
        Ok(())
    }

    fn delay_frames(&self) -> u64 {
        (self.queued() / self.channels) as u64
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{Mutex, atomic::AtomicBool, atomic::Ordering},
    };

    use super::Queue;

    fn queue(samples: &[i32]) -> Queue {
        Queue {
            samples: Mutex::new(samples.iter().copied().collect::<VecDeque<_>>()),
            failed: AtomicBool::new(false),
            paused: AtomicBool::new(false),
        }
    }

    #[test]
    fn paused_plays_silence_and_keeps_the_queue() {
        let queue = queue(&[1, 2, 3, 4]);
        queue.paused.store(true, Ordering::Release);
        let mut out = [9i32; 2];
        queue.fill(&mut out, |s| s);
        assert_eq!(out, [0, 0]);
        assert_eq!(queue.samples.lock().unwrap().len(), 4);

        // Resuming carries on from the same sample.
        queue.paused.store(false, Ordering::Release);
        queue.fill(&mut out, |s| s);
        assert_eq!(out, [1, 2]);
    }

    #[test]
    fn a_dry_queue_plays_silence() {
        let queue = queue(&[5]);
        let mut out = [9i32; 3];
        queue.fill(&mut out, |s| s);
        assert_eq!(out, [5, 0, 0]);
    }
}
