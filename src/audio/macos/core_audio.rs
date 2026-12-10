//! macOS CoreAudio output through CPAL.
//!
//! Streams are opened at the source sample rate and use an integer device
//! format whenever possible. CoreAudio float output is also supported for
//! sources up to 24-bit, which fit exactly in `f32`.
//!
//! The device's physical format (what goes to the hardware) is set to an
//! integer format with at least the source's bits, since CoreAudio converts
//! our samples to it. In exclusive mode the device is held in hog mode.

use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

use anyhow::{Context, bail};
use cpal::{
    Device, SampleFormat, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use tracing::{info, warn};

use super::device_props::{self, HogMode};
use crate::audio::{
    format::StreamFormat,
    output::{DeviceInfo, OutputStream, RateSupport},
};

const BUFFER_FRAMES: usize = 8192;
const WRITE_WAIT: Duration = Duration::from_secs(5);

struct Ring {
    samples: VecDeque<i32>,
    capacity_samples: usize,
    channels: usize,
    paused: bool,
}

impl Ring {
    fn new(channels: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(BUFFER_FRAMES * channels),
            capacity_samples: BUFFER_FRAMES * channels,
            channels,
            paused: false,
        }
    }

    fn queued_frames(&self) -> u64 {
        (self.samples.len() / self.channels) as u64
    }
}

pub fn list_devices() -> anyhow::Result<Vec<DeviceInfo>> {
    let host = cpal::default_host();
    let default_name = host
        .default_output_device()
        .and_then(|device| device.description().ok().map(|d| d.name().to_owned()));

    let mut devices = Vec::new();
    if let Ok(list) = host.devices() {
        for device in list {
            if !device.supports_output() {
                continue;
            }
            if let Ok(description) = device.description() {
                let name = description.name().to_owned();
                let mut formats = Vec::new();
                if let Ok(configs) = device.supported_output_configs() {
                    for config in configs {
                        if config.channels() == 1 || config.channels() == 2 {
                            // Enumerating native rates exactly is not required;
                            // CPAL exposes ranges and device-specific configs.
                            formats.push(RateSupport {
                                sample_rate: config.min_sample_rate(),
                                bits: match config.sample_format() {
                                    SampleFormat::I16 => vec![16],
                                    SampleFormat::I32 => vec![24, 32],
                                    SampleFormat::F32 => vec![16, 24],
                                    _ => continue,
                                },
                            });
                        }
                    }
                }
                devices.push(DeviceInfo {
                    is_default: default_name.as_deref() == Some(name.as_str()),
                    name,
                    bit_perfect_formats: Some(formats),
                });
            }
        }
    }
    Ok(devices)
}

fn find_device(name: Option<&str>) -> anyhow::Result<Device> {
    let host = cpal::default_host();
    if let Some(name) = name {
        for device in host.devices()? {
            if device
                .description()
                .is_ok_and(|description| description.name() == name)
            {
                return Ok(device);
            }
        }
        bail!("CoreAudio output device {name:?} was not found")
    }
    host.default_output_device()
        .context("no default CoreAudio output device is available")
}

fn find_config(
    device: &Device,
    format: StreamFormat,
) -> anyhow::Result<(StreamConfig, SampleFormat)> {
    let channels = format.channels;
    let rate = format.sample_rate;
    let configs = device.supported_output_configs()?;

    let wanted_formats = match format.bits_per_sample {
        0..=16 => [
            Some(SampleFormat::I16),
            Some(SampleFormat::I32),
            Some(SampleFormat::F32),
        ],
        17..=24 => [None, Some(SampleFormat::I32), Some(SampleFormat::F32)],
        _ => [None, Some(SampleFormat::I32), None],
    };

    for wanted in wanted_formats.into_iter().flatten() {
        for range in configs.clone() {
            if range.channels() != channels {
                continue;
            }
            if range.sample_format() != wanted {
                continue;
            }
            if let Some(supported) = range.try_with_sample_rate(rate) {
                return Ok((supported.config(), wanted));
            }
        }
    }

    bail!(
        "CoreAudio device has no lossless {} Hz, {}-channel, {}-bit configuration",
        format.sample_rate,
        format.channels,
        format.bits_per_sample
    )
}

pub fn open(
    device_name: Option<&str>,
    format: StreamFormat,
    exclusive: bool,
) -> anyhow::Result<Box<dyn OutputStream>> {
    let device = find_device(device_name)?;
    let actual_name = device.description()?.name().to_owned();
    let device_id = device_props::device_id(device.id()?.id())
        .with_context(|| format!("finding {actual_name} in CoreAudio"))?;
    let (config, sample_format) = find_config(&device, format)?;
    // Taken before the stream is built, so that no other app is mixed in
    // from the first sample, and held until the stream is dropped.
    let hog = if exclusive {
        Some(HogMode::take(device_id, &actual_name)?)
    } else {
        None
    };
    // CPAL sets only the rate, so the hardware would keep whatever bit depth
    // it had; set one that holds every bit of this stream.
    let wanted = device_props::set_physical_format(
        device_id,
        format.sample_rate,
        format.bits_per_sample,
        &actual_name,
    )?;
    let ring = Arc::new((
        Mutex::new(Ring::new(format.channels as usize)),
        Condvar::new(),
    ));
    let callback_ring = Arc::clone(&ring);
    let error_name = actual_name.clone();

    let error_callback = move |error: cpal::Error| {
        warn!(device = %error_name, %error, "CoreAudio stream error");
    };

    let stream = match sample_format {
        SampleFormat::I16 => {
            let ring = Arc::clone(&callback_ring);
            device.build_output_stream(
                config,
                move |data: &mut [i16], _| fill_i16(data, &ring),
                error_callback,
                None,
            )?
        }
        SampleFormat::I32 => {
            let ring = Arc::clone(&callback_ring);
            device.build_output_stream(
                config,
                move |data: &mut [i32], _| fill_i32(data, &ring),
                error_callback,
                None,
            )?
        }
        SampleFormat::F32 => {
            let ring = Arc::clone(&callback_ring);
            device.build_output_stream(
                config,
                move |data: &mut [f32], _| fill_f32(data, &ring),
                error_callback,
                None,
            )?
        }
        _ => unreachable!("only supported lossless sample formats are selected"),
    };
    stream.play()?;

    // What the hardware really runs at: CoreAudio converts our samples to
    // this, so it must hold every source bit for playback to be bit-perfect.
    // Building the stream can reset the hardware format; put it back if so.
    let mut physical = device_props::physical_format(device_id)?;
    if physical != wanted {
        physical = device_props::set_physical_format(
            device_id,
            format.sample_rate,
            format.bits_per_sample,
            &actual_name,
        )?;
    }
    let mode = if hog.is_some() { "exclusive" } else { "shared" };
    let description = format!(
        "CoreAudio {mode}: {actual_name}, {format}, sent as {sample_format:?}, device runs at {physical}"
    );
    info!("{description}");
    Ok(Box::new(CoreAudioStream {
        _stream: stream,
        _hog: hog,
        ring,
        channels: format.channels as usize,
        description,
    }))
}

// These callbacks fill directly, keeping no allocation in the real-time path.
fn fill_i16(data: &mut [i16], ring: &Arc<(Mutex<Ring>, Condvar)>) {
    let (lock, condvar) = ring.as_ref();
    let mut state = lock.lock().unwrap();
    for output in data.iter_mut() {
        if state.paused {
            *output = 0;
        } else if let Some(sample) = state.samples.pop_front() {
            *output = (sample >> 16) as i16;
        } else {
            *output = 0;
        }
    }
    condvar.notify_all();
}

fn fill_i32(data: &mut [i32], ring: &Arc<(Mutex<Ring>, Condvar)>) {
    let (lock, condvar) = ring.as_ref();
    let mut state = lock.lock().unwrap();
    for output in data.iter_mut() {
        if state.paused {
            *output = 0;
        } else if let Some(sample) = state.samples.pop_front() {
            *output = sample;
        } else {
            *output = 0;
        }
    }
    condvar.notify_all();
}

fn fill_f32(data: &mut [f32], ring: &Arc<(Mutex<Ring>, Condvar)>) {
    let (lock, condvar) = ring.as_ref();
    let mut state = lock.lock().unwrap();
    for output in data.iter_mut() {
        *output = if state.paused {
            0.0
        } else {
            state.samples.pop_front().map_or(0.0, sample_to_f32)
        };
    }
    condvar.notify_all();
}

fn sample_to_f32(sample: i32) -> f32 {
    sample as f32 / 2_147_483_648.0
}

struct CoreAudioStream {
    _stream: Stream,
    /// Declared after `_stream` so the stream stops before the device is
    /// released to other apps.
    _hog: Option<HogMode>,
    ring: Arc<(Mutex<Ring>, Condvar)>,
    channels: usize,
    description: String,
}

impl OutputStream for CoreAudioStream {
    fn description(&self) -> &str {
        &self.description
    }

    fn write(&mut self, samples: &[i32]) -> anyhow::Result<usize> {
        let frames = samples.len() / self.channels;
        if frames == 0 {
            return Ok(0);
        }
        let (lock, condvar) = self.ring.as_ref();
        let mut state = lock.lock().unwrap();
        let deadline = std::time::Instant::now() + WRITE_WAIT;
        while state.samples.len() >= state.capacity_samples {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                bail!("timed out waiting for CoreAudio buffer space");
            }
            let (next, timeout) = condvar.wait_timeout(state, remaining).unwrap();
            state = next;
            if timeout.timed_out() {
                bail!("timed out waiting for CoreAudio buffer space");
            }
        }

        let available_frames = (state.capacity_samples - state.samples.len()) / self.channels;
        let written = frames.min(available_frames);
        state.samples.extend(&samples[..written * self.channels]);
        Ok(written)
    }

    fn set_paused(&mut self, paused: bool) -> anyhow::Result<()> {
        let (lock, _) = self.ring.as_ref();
        lock.lock().unwrap().paused = paused;
        if paused {
            self._stream.pause()?;
        } else {
            self._stream.play()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        let (lock, condvar) = self.ring.as_ref();
        lock.lock().unwrap().samples.clear();
        condvar.notify_all();
        Ok(())
    }

    fn drain(&mut self) -> anyhow::Result<()> {
        let (lock, condvar) = self.ring.as_ref();
        let mut state = lock.lock().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while state.queued_frames() > 0 {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next, timeout) = condvar.wait_timeout(state, remaining).unwrap();
            state = next;
            if timeout.timed_out() {
                break;
            }
        }
        Ok(())
    }

    fn delay_frames(&self) -> u64 {
        let (lock, _) = self.ring.as_ref();
        lock.lock().unwrap().queued_frames()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn float_output_preserves_24_bit_samples_exactly() {
        for sample in [
            i32::MIN,
            -0x7f_ffff00,
            -0x0000_0100,
            0,
            0x0000_0100,
            0x7f_ffff00,
        ] {
            let float = super::sample_to_f32(sample);
            assert_eq!((float * 2_147_483_648.0) as i32, sample);
        }
    }
}
