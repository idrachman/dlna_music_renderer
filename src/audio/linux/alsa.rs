//! ALSA (Linux). For bit-perfect playback use a `hw:` device, which talks to
//! the DAC directly; `default` usually goes through dmix, PulseAudio or
//! PipeWire, which may resample.

use alsa::{
    Direction, ValueOr,
    device_name::HintIter,
    pcm::{Access, Format, HwParams, PCM, State},
};
use anyhow::{Context, anyhow};
use tracing::{info, warn};

use crate::audio::failure::PlaybackError;
use crate::audio::format::{DeviceSample, StreamFormat};
use crate::audio::output::{DeviceInfo, OutputStream};

/// errno values in ALSA errors (`alsa::Error::errno`, positive).
const ENOENT: i32 = 2;
const EBUSY: i32 = 16;

/// Target device buffer and period, in microseconds.
const BUFFER_TIME_US: u32 = 500_000;
const PERIOD_TIME_US: u32 = 100_000;

fn alsa_format(layout: DeviceSample) -> Option<Format> {
    match layout {
        DeviceSample::S16 => Some(Format::S16LE),
        DeviceSample::S24Packed => Some(Format::S243LE),
        DeviceSample::S24In32Low => Some(Format::S24LE),
        DeviceSample::S32 => Some(Format::S32LE),
        // ALSA's 24-in-32 layout is low-aligned; the high-aligned one is S32.
        DeviceSample::S24In32High => None,
    }
}

/// PCM devices from ALSA's hints. Formats are not probed here.
pub fn list_devices() -> anyhow::Result<Vec<DeviceInfo>> {
    Ok(HintIter::new_str(None, "pcm")?
        .filter(|hint| hint.direction != Some(Direction::Capture))
        .filter_map(|hint| hint.name)
        .map(|name| DeviceInfo {
            is_default: name == "default",
            name,
            bit_perfect_formats: None,
        })
        .collect())
}

/// Whether a seek leaves the stream as it is. Stopping and restarting a
/// running stream has left a USB DAC (Singxer G2) refusing audio with an I/O
/// error, so it is kept running and what is queued (up to the buffer, about
/// half a second) plays out. A stream in any other state is not running, and
/// is flushed so that no old audio is heard later.
fn keeps_running_through_seek(state: State) -> bool {
    state == State::Running
}

pub fn open(
    device_name: Option<&str>,
    format: StreamFormat,
) -> anyhow::Result<Box<dyn OutputStream>> {
    let name = device_name.unwrap_or("default");
    if device_name.is_none() {
        warn!(
            "no [audio] output_device set; ALSA 'default' may resample. Set a hw: device for bit-perfect output"
        );
    }
    let pcm = PCM::new(name, Direction::Playback, false)
        .map_err(|error| {
            let device = name.to_owned();
            match error.errno() {
                EBUSY => anyhow!(PlaybackError::DeviceInUse { device }),
                ENOENT => anyhow!(PlaybackError::DeviceNotFound { device }),
                _ => anyhow!(error),
            }
        })
        .with_context(|| format!("opening ALSA device {name:?}"))?;

    let layout = {
        let params = HwParams::any(&pcm)?;
        params.set_access(Access::RWInterleaved)?;
        // Refuse ALSA's own resampling; the rate must be native.
        params.set_rate_resample(false)?;
        params
            .set_channels(u32::from(format.channels))
            .map_err(|_| {
                anyhow!(PlaybackError::ChannelsNotSupported {
                    device: name.to_owned(),
                    channels: format.channels,
                })
            })?;
        params
            .set_rate(format.sample_rate, ValueOr::Nearest)
            .map_err(|_| {
                anyhow!(PlaybackError::RateNotSupported {
                    device: name.to_owned(),
                    format,
                    highest: params.get_rate_max().ok(),
                })
            })?;

        let layout = DeviceSample::PREFERENCE
            .into_iter()
            .filter(|layout| layout.is_lossless_for(format.bits_per_sample))
            .find(|&layout| alsa_format(layout).is_some_and(|f| params.test_format(f).is_ok()));
        let Some(layout) = layout else {
            return Err(anyhow!(PlaybackError::BitDepthNotSupported {
                device: name.to_owned(),
                format,
                highest: None,
            }))
            .with_context(|| {
                format!(
                    "{name} has no sample format that carries {}-bit audio unchanged",
                    format.bits_per_sample
                )
            });
        };
        params.set_format(alsa_format(layout).expect("filtered above"))?;
        params.set_buffer_time_near(BUFFER_TIME_US, ValueOr::Nearest)?;
        params.set_period_time_near(PERIOD_TIME_US, ValueOr::Nearest)?;
        // Each setting was accepted on its own; the device can still refuse
        // the combination.
        pcm.hw_params(&params).map_err(|error| {
            anyhow!(error).context(PlaybackError::FormatNotSupported {
                device: name.to_owned(),
                format,
            })
        })?;
        layout
    };

    let current = pcm.hw_params_current()?;
    let actual_rate = current.get_rate()?;
    if actual_rate != format.sample_rate {
        return Err(anyhow!(PlaybackError::RateNotSupported {
            device: name.to_owned(),
            format,
            highest: None,
        }))
        .with_context(|| {
            format!(
                "{name} runs at {actual_rate} Hz instead of {} Hz",
                format.sample_rate
            )
        });
    }
    let can_pause = current.can_pause();
    drop(current);

    let description = format!("ALSA: {name}, {format}, sent as {layout}");
    info!("{description}");
    Ok(Box::new(AlsaStream {
        pcm,
        layout,
        channels: usize::from(format.channels),
        can_pause,
        bytes: Vec::new(),
        description,
    }))
}

struct AlsaStream {
    pcm: PCM,
    layout: DeviceSample,
    channels: usize,
    /// Hardware pause support; without it, pausing drops the buffer.
    can_pause: bool,
    bytes: Vec<u8>,
    description: String,
}

impl OutputStream for AlsaStream {
    fn description(&self) -> &str {
        &self.description
    }

    fn write(&mut self, samples: &[i32]) -> anyhow::Result<usize> {
        let frames = samples.len() / self.channels;
        if frames == 0 {
            return Ok(0);
        }
        self.bytes.clear();
        self.layout
            .pack(&samples[..frames * self.channels], &mut self.bytes);
        match self.pcm.io_bytes().writei(&self.bytes) {
            Ok(written) => Ok(written),
            Err(error) => {
                // Underrun (EPIPE) or suspend: recover and let the caller retry.
                // The state is read first, as recovering changes it.
                warn!(%error, state = ?self.pcm.state(), "ALSA write error");
                self.pcm
                    .try_recover(error, true)
                    .context("ALSA write failed")?;
                Ok(0)
            }
        }
    }

    fn set_paused(&mut self, paused: bool) -> anyhow::Result<()> {
        // A flush while paused (seek) leaves the stream prepared rather
        // than paused, so act on the actual state.
        match (paused, self.pcm.state()) {
            (true, State::Running) if self.can_pause => self.pcm.pause(true)?,
            (true, State::Running) => self.pcm.drop()?,
            (false, State::Paused) => self.pcm.pause(false)?,
            (false, State::Setup) => self.pcm.prepare()?,
            // Prepared streams start on the next write.
            _ => {}
        }
        Ok(())
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        self.pcm.drop()?;
        self.pcm.prepare()?;
        Ok(())
    }

    fn flush_for_seek(&mut self) -> anyhow::Result<()> {
        if keeps_running_through_seek(self.pcm.state()) {
            return Ok(());
        }
        self.flush()
    }

    fn drain(&mut self) -> anyhow::Result<()> {
        self.pcm.drain()?;
        self.pcm.prepare()?;
        Ok(())
    }

    fn delay_frames(&self) -> u64 {
        self.pcm.delay().map_or(0, |frames| frames.max(0) as u64)
    }
}

impl Drop for AlsaStream {
    fn drop(&mut self) {
        let _ = self.pcm.drop();
    }
}

#[cfg(test)]
mod tests {
    use alsa::pcm::State;

    use super::keeps_running_through_seek;

    #[test]
    fn only_a_running_stream_is_left_alone_by_a_seek() {
        assert!(keeps_running_through_seek(State::Running));
        for state in [State::Paused, State::Setup, State::Prepared, State::XRun] {
            assert!(!keeps_running_through_seek(state), "{state:?}");
        }
    }
}
