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

use crate::audio::format::StreamFormat;
use crate::audio::output::{DeviceInfo, OutputStream};

/// How much audio may be queued ahead of the driver.
const QUEUE_SECONDS: f64 = 0.5;
const WRITE_POLL: Duration = Duration::from_millis(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

fn host() -> anyhow::Result<cpal::Host> {
    cpal::host_from_id(cpal::HostId::Asio).context("the ASIO host is unavailable")
}

/// Installed ASIO drivers. Formats are not probed: querying an ASIO driver
/// loads it, and most drivers allow only one client at a time.
pub fn list_devices() -> anyhow::Result<Vec<DeviceInfo>> {
    let host = host()?;
    let default_name = host
        .default_output_device()
        .and_then(|device| device.description().ok())
        .map(|description| description.name().to_owned());
    Ok(host
        .output_devices()?
        .filter_map(|device| device.description().ok())
        .map(|description| DeviceInfo {
            is_default: default_name.as_deref() == Some(description.name()),
            name: description.name().to_owned(),
            bit_perfect_formats: None,
        })
        .collect())
}

struct Queue {
    samples: Mutex<VecDeque<i32>>,
    failed: AtomicBool,
}

pub fn open(
    device_name: Option<&str>,
    format: StreamFormat,
) -> anyhow::Result<Box<dyn OutputStream>> {
    let host = host()?;
    let device = match device_name {
        Some(name) => host
            .output_devices()?
            .find(|device| device.description().is_ok_and(|d| d.name() == name))
            .with_context(|| format!("no ASIO driver named {name:?}"))?,
        None => host
            .default_output_device()
            .ok_or_else(|| anyhow!("no ASIO driver is installed"))?,
    };
    let device_label = device
        .description()
        .map(|d| d.name().to_owned())
        .unwrap_or_else(|_| "ASIO driver".into());

    let rate_supported = device.supported_output_configs()?.any(|range| {
        range.channels() == format.channels
            && (range.min_sample_rate()..=range.max_sample_rate()).contains(&format.sample_rate)
    });
    if !rate_supported {
        bail!("{device_label} cannot play {format} without conversion");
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
        bail!(
            "{device_label} uses {sample_format} samples, which cannot carry {}-bit audio unchanged",
            format.bits_per_sample
        );
    }

    let config = StreamConfig {
        channels: format.channels,
        sample_rate: format.sample_rate,
        buffer_size: cpal::BufferSize::Default,
    };
    let queue = Arc::new(Queue {
        samples: Mutex::new(VecDeque::new()),
        failed: AtomicBool::new(false),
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
        stream,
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
    let stream = device.build_output_stream(
        config,
        move |out: &mut [T], _| match source.samples.try_lock() {
            Ok(mut samples) => {
                for slot in out.iter_mut() {
                    *slot = samples.pop_front().map_or(T::EQUILIBRIUM, convert);
                }
            }
            Err(_) => out.fill(T::EQUILIBRIUM),
        },
        move |stream_error| {
            error!(%stream_error, "ASIO stream error");
            errors.failed.store(true, Ordering::Relaxed);
        },
        None,
    )?;
    Ok(stream)
}

struct AsioStream {
    stream: Stream,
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
        if paused {
            self.stream.pause()?;
        } else {
            self.stream.play()?;
        }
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
