//! WASAPI output (Windows).
//!
//! Exclusive mode (the default): the device receives our samples as-is,
//! bypassing the Windows mixer and its resampler.
//!
//! Shared mode (`[audio] exclusive = false`): NOT bit-perfect. The stream
//! goes through the Windows mixer, which converts it to its own format,
//! resamples it to the rate set in Sound settings, mixes in other sounds
//! and applies the volume slider. DSD is refused before it gets here.
//!
//! Uses event-driven timing. In exclusive event mode the device asks for one
//! whole buffer per event, so samples are staged until a full buffer is
//! ready. In shared mode, each event frees some of the buffer, and as much
//! as fits is written straight away.

use anyhow::{Context, anyhow};
use tracing::{debug, info};
use wasapi::{
    AudioClient, AudioRenderClient, BufferFlags, Device, DeviceEnumerator, Direction, Handle,
    SampleType, StreamMode, WasapiError, WaveFormat, calculate_period_100ns, initialize_mta,
};

use crate::audio::failure::{PlaybackError, classify_refusal};
use crate::audio::format::{DeviceSample, StreamFormat};
use crate::audio::output::{DeviceInfo, OutputStream, RateSupport};

/// HRESULT AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED: retry with the size the driver suggests.
const BUFFER_SIZE_NOT_ALIGNED: u32 = 0x8889_0019;
/// HRESULT AUDCLNT_E_DEVICE_IN_USE: another application has the device in
/// exclusive mode.
const DEVICE_IN_USE: u32 = 0x8889_000A;
/// Many Intel HDA drivers need periods aligned to 128 bytes.
const PERIOD_ALIGNMENT_BYTES: u32 = 128;
const EVENT_TIMEOUT_MS: u32 = 2000;
/// Shared mode buffer: 100 ms, in 100-ns units.
const SHARED_BUFFER_HNS: i64 = 1_000_000;

/// Layouts WASAPI can express with WAVEFORMATEXTENSIBLE, as
/// (layout, container bits, valid bits).
const LAYOUTS: [(DeviceSample, usize, usize); 4] = [
    (DeviceSample::S16, 16, 16),
    (DeviceSample::S24In32High, 32, 24),
    (DeviceSample::S24Packed, 24, 24),
    (DeviceSample::S32, 32, 32),
];

/// Rates checked when listing devices: the 44.1 and 48 kHz families, up to
/// those DSD256 (705.6 kHz) and DSD512 (1411.2 kHz) need over DoP.
const PROBE_RATES: [u32; 11] = [
    44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000, 705_600, 768_000, 1_411_200,
];

/// Active playback devices, each with the stereo formats it accepts in
/// exclusive mode (i.e. what it can play bit-perfect).
pub fn list_devices() -> anyhow::Result<Vec<DeviceInfo>> {
    let _ = initialize_mta();
    let enumerator = DeviceEnumerator::new()?;
    let default_id = enumerator
        .get_default_device(&Direction::Render)
        .and_then(|device| device.get_id())
        .ok();
    let collection = enumerator.get_device_collection(&Direction::Render)?;

    let mut devices = Vec::new();
    for index in 0..collection.get_nbr_devices()? {
        let device = collection.get_device_at_index(index)?;
        devices.push(DeviceInfo {
            name: device.get_friendlyname()?,
            is_default: default_id.is_some() && device.get_id().ok() == default_id,
            bit_perfect_formats: Some(probe_exclusive_formats(&device, &PROBE_RATES)),
        });
    }
    Ok(devices)
}

/// Asks the driver which of `rates`, at which bit depths, it accepts in
/// exclusive mode, in stereo. Only queries; the device is not opened.
fn probe_exclusive_formats(device: &Device, rates: &[u32]) -> Vec<RateSupport> {
    let Ok(client) = device.get_iaudioclient() else {
        return Vec::new();
    };
    rates
        .iter()
        .filter_map(|&sample_rate| {
            let mut bits: Vec<u16> = LAYOUTS
                .iter()
                .filter(|(_, store_bits, valid_bits)| {
                    let request = WaveFormat::new(
                        *store_bits,
                        *valid_bits,
                        &SampleType::Int,
                        sample_rate as usize,
                        2,
                        None,
                    );
                    client.is_supported_exclusive_with_quirks(&request).is_ok()
                })
                .map(|(layout, ..)| layout.valid_bits())
                .collect();
            bits.dedup();
            (!bits.is_empty()).then_some(RateSupport { sample_rate, bits })
        })
        .collect()
}

/// Explains a failed `IAudioClient::Initialize`, recognising a device that
/// another application holds in exclusive mode.
fn initialise_error(error: WasapiError, device_label: &str, shared: bool) -> anyhow::Error {
    let in_use = matches!(&error, WasapiError::Windows(e) if e.code().0 as u32 == DEVICE_IN_USE);
    let error = if in_use {
        anyhow!(PlaybackError::DeviceInUse {
            device: device_label.to_owned()
        })
    } else {
        anyhow!(error)
    };
    let mode = if shared { "shared" } else { "exclusive" };
    error.context(format!("opening {device_label} in {mode} mode"))
}

/// Opens the device for `format`, exclusively unless `exclusive` is false.
pub fn open(
    device_name: Option<&str>,
    format: StreamFormat,
    exclusive: bool,
) -> anyhow::Result<Box<dyn OutputStream>> {
    // COM must be initialised on every thread that uses WASAPI; repeated
    // calls on the same thread are harmless.
    let _ = initialize_mta();
    let enumerator = DeviceEnumerator::new()?;
    let device = match device_name {
        Some(name) => enumerator
            .get_device_collection(&Direction::Render)?
            .get_device_with_name(name)
            .map_err(|error| match error {
                WasapiError::DeviceNotFound(_) => anyhow!(PlaybackError::DeviceNotFound {
                    device: name.to_owned()
                }),
                other => anyhow!(other),
            })
            .with_context(|| format!("no WASAPI output device named {name:?}"))?,
        None => enumerator.get_default_device(&Direction::Render)?,
    };
    let device_label = device
        .get_friendlyname()
        .unwrap_or_else(|_| "default device".into());

    if !exclusive {
        return open_shared(device, device_label, format);
    }

    let rate = format.sample_rate as usize;
    let channels = usize::from(format.channels);
    let chosen = DeviceSample::PREFERENCE.iter().find_map(|&wanted| {
        let &(layout, store_bits, valid_bits) =
            LAYOUTS.iter().find(|(layout, ..)| *layout == wanted)?;
        if !layout.is_lossless_for(format.bits_per_sample) {
            return None;
        }
        let request = WaveFormat::new(
            store_bits,
            valid_bits,
            &SampleType::Int,
            rate,
            channels,
            None,
        );
        let client = device.get_iaudioclient().ok()?;
        let accepted = client.is_supported_exclusive_with_quirks(&request).ok()?;
        Some((layout, client, accepted))
    });
    let Some((layout, client, wave_format)) = chosen else {
        // Work out why from what the device does accept, including at the
        // track's own rate.
        let mut rates = PROBE_RATES.to_vec();
        if !rates.contains(&format.sample_rate) {
            rates.push(format.sample_rate);
        }
        let supported = probe_exclusive_formats(&device, &rates);
        return Err(anyhow!(classify_refusal(&device_label, format, &supported))).with_context(
            || format!("{device_label} cannot play {format} in exclusive mode without conversion"),
        );
    };

    let (default_period, _) = client.get_device_period()?;
    let period = client.calculate_aligned_period_near(
        default_period,
        Some(PERIOD_ALIGNMENT_BYTES),
        &wave_format,
    )?;
    let (endpoint, period) =
        Endpoint::connect(&device, client, &wave_format, period, &device_label, false)?;
    let buffer_frames = endpoint.client.get_buffer_size()? as usize;
    let description = format!(
        "WASAPI exclusive: {device_label}, {format}, sent as {layout}, {buffer_frames}-frame buffer"
    );
    info!("{description}");

    Ok(Box::new(WasapiStream {
        endpoint: Some(endpoint),
        device,
        device_label,
        wave_format,
        period,
        shared: false,
        layout,
        channels,
        buffer_frames,
        staged: Vec::with_capacity(buffer_frames * channels),
        bytes: Vec::new(),
        started: false,
        description,
    }))
}

/// Shared mode: the track's own format is handed to Windows, which converts
/// and resamples it to the mixer's format (`AUTOCONVERTPCM`).
fn open_shared(
    device: Device,
    device_label: String,
    format: StreamFormat,
) -> anyhow::Result<Box<dyn OutputStream>> {
    let channels = usize::from(format.channels);
    let &(layout, store_bits, valid_bits) = DeviceSample::PREFERENCE
        .iter()
        .filter_map(|&wanted| LAYOUTS.iter().find(|(layout, ..)| *layout == wanted))
        .find(|(layout, ..)| layout.is_lossless_for(format.bits_per_sample))
        .ok_or_else(|| anyhow!("no WASAPI sample layout holds {format}"))?;
    let wave_format = WaveFormat::new(
        store_bits,
        valid_bits,
        &SampleType::Int,
        format.sample_rate as usize,
        channels,
        None,
    );
    let client = device.get_iaudioclient()?;
    let mixer_rate = client
        .get_mixformat()
        .map(|mix| mix.get_samplespersec())
        .ok();
    let (endpoint, period) = Endpoint::connect(
        &device,
        client,
        &wave_format,
        SHARED_BUFFER_HNS,
        &device_label,
        true,
    )?;
    let buffer_frames = endpoint.client.get_buffer_size()? as usize;
    let mixer = match mixer_rate {
        Some(rate) if rate == format.sample_rate => format!("Windows mixer at {rate} Hz"),
        Some(rate) => format!("Windows mixer resamples to {rate} Hz"),
        None => "Windows mixer".to_owned(),
    };
    let description = format!(
        "WASAPI shared (not bit-perfect): {device_label}, {format}, sent as {layout}, {mixer}"
    );
    info!("{description}");

    Ok(Box::new(WasapiStream {
        endpoint: Some(endpoint),
        device,
        device_label,
        wave_format,
        period,
        shared: true,
        layout,
        channels,
        buffer_frames,
        staged: Vec::new(),
        bytes: Vec::new(),
        started: false,
        description,
    }))
}

/// An initialised client and the services playback uses. Dropping it
/// releases the device.
struct Endpoint {
    client: AudioClient,
    render: AudioRenderClient,
    event: Handle,
}

impl Endpoint {
    /// Initialises `client` in exclusive event mode, or shared event mode
    /// when `shared`. Returns the endpoint and the period actually used,
    /// which the driver may have realigned. In shared mode `period` is the
    /// buffer duration.
    fn connect(
        device: &Device,
        mut client: AudioClient,
        wave_format: &WaveFormat,
        period: i64,
        device_label: &str,
        shared: bool,
    ) -> anyhow::Result<(Self, i64)> {
        let initialise = |client: &mut AudioClient, period_hns| {
            let mode = if shared {
                StreamMode::EventsShared {
                    autoconvert: true,
                    buffer_duration_hns: period_hns,
                }
            } else {
                StreamMode::EventsExclusive { period_hns }
            };
            client.initialize_client(wave_format, &Direction::Render, &mode)
        };
        let period = match initialise(&mut client, period) {
            Ok(()) => period,
            Err(WasapiError::Windows(error))
                if error.code().0 as u32 == BUFFER_SIZE_NOT_ALIGNED =>
            {
                // Documented recovery: ask for the aligned size, then retry on a new client.
                let frames = client.get_buffer_size()?;
                let aligned = calculate_period_100ns(
                    i64::from(frames),
                    wave_format.get_samplespersec() as i64,
                );
                debug!(frames, "WASAPI period not aligned, retrying");
                client = device.get_iaudioclient()?;
                initialise(&mut client, aligned)
                    .map_err(|error| initialise_error(error, device_label, shared))?;
                aligned
            }
            Err(error) => return Err(initialise_error(error, device_label, shared)),
        };
        let event = client.set_get_eventhandle()?;
        let render = client.get_audiorenderclient()?;
        Ok((
            Self {
                client,
                render,
                event,
            },
            period,
        ))
    }
}

struct WasapiStream {
    /// Always `Some`, except briefly while [`WasapiStream::reconnect`] swaps it.
    endpoint: Option<Endpoint>,
    device: Device,
    device_label: String,
    wave_format: WaveFormat,
    period: i64,
    /// Shared mode: written as space frees up, not a whole buffer at a time.
    shared: bool,
    layout: DeviceSample,
    channels: usize,
    /// The device buffer, which in exclusive mode is also the amount
    /// requested per event.
    buffer_frames: usize,
    /// Exclusive mode: samples waiting for a full buffer. Unused when shared.
    staged: Vec<i32>,
    bytes: Vec<u8>,
    started: bool,
    description: String,
}

impl WasapiStream {
    fn endpoint(&self) -> &Endpoint {
        self.endpoint.as_ref().expect("WASAPI endpoint missing")
    }

    /// Releases the device and initialises a new client on it.
    ///
    /// Used instead of `IAudioClient::Reset` to restart the stream: some
    /// drivers (seen with Realtek in exclusive event mode) request data a few
    /// percent slower than real time after Stop and Reset, and fill the gap
    /// themselves, which is heard as distortion. A new client keeps pace.
    fn reconnect(&mut self) -> anyhow::Result<()> {
        // The old client must be gone before a new one can take the device.
        self.endpoint = None;
        let client = self.device.get_iaudioclient()?;
        let (endpoint, period) = Endpoint::connect(
            &self.device,
            client,
            &self.wave_format,
            self.period,
            &self.device_label,
            self.shared,
        )?;
        let buffer_frames = endpoint.client.get_buffer_size()? as usize;
        if buffer_frames != self.buffer_frames {
            debug!(buffer_frames, "WASAPI buffer size changed on reconnect");
            self.buffer_frames = buffer_frames;
        }
        self.period = period;
        self.endpoint = Some(endpoint);
        Ok(())
    }

    /// Hands one full buffer to the device. The first buffer is written
    /// before starting the stream; later ones wait for the device's event.
    fn submit(&mut self, silent: bool) -> anyhow::Result<()> {
        if self.started {
            self.endpoint()
                .event
                .wait_for_event(EVENT_TIMEOUT_MS)
                .map_err(|_| anyhow!("the audio device stopped requesting data"))?;
        }
        self.bytes.clear();
        let flags = if silent {
            self.bytes.resize(
                self.buffer_frames * self.channels * self.layout.container_bytes(),
                0,
            );
            Some(BufferFlags {
                silent: true,
                ..BufferFlags::none()
            })
        } else {
            self.layout.pack(&self.staged, &mut self.bytes);
            None
        };
        self.endpoint()
            .render
            .write_to_device(self.buffer_frames, &self.bytes, flags)?;
        self.staged.clear();
        if !self.started {
            self.endpoint().client.start_stream()?;
            self.started = true;
        }
        Ok(())
    }

    /// Shared mode: writes as many frames as the buffer has room for,
    /// waiting for the device only when it is full. The stream starts once
    /// the first buffer is full, or at [`OutputStream::drain`].
    fn write_shared(&mut self, samples: &[i32]) -> anyhow::Result<usize> {
        let available = loop {
            let endpoint = self.endpoint();
            let available = endpoint.client.get_available_space_in_frames()? as usize;
            if available > 0 {
                break available;
            }
            if !self.started {
                endpoint.client.start_stream()?;
                self.started = true;
            }
            self.endpoint()
                .event
                .wait_for_event(EVENT_TIMEOUT_MS)
                .map_err(|_| anyhow!("the audio device stopped requesting data"))?;
        };
        let frames = available.min(samples.len() / self.channels);
        if frames == 0 {
            return Ok(0);
        }
        self.bytes.clear();
        self.layout
            .pack(&samples[..frames * self.channels], &mut self.bytes);
        self.endpoint()
            .render
            .write_to_device(frames, &self.bytes, None)?;
        Ok(frames)
    }

    /// Shared mode: plays out what is in the buffer, then stops.
    fn drain_shared(&mut self) -> anyhow::Result<()> {
        let padding = |stream: &Self| stream.endpoint().client.get_current_padding();
        if !self.started && padding(self)? > 0 {
            self.endpoint().client.start_stream()?;
            self.started = true;
        }
        if self.started {
            while padding(self)? > 0 {
                if self
                    .endpoint()
                    .event
                    .wait_for_event(EVENT_TIMEOUT_MS)
                    .is_err()
                {
                    break;
                }
            }
            self.endpoint().client.stop_stream()?;
            self.endpoint().client.reset_stream()?;
            self.started = false;
        }
        Ok(())
    }
}

impl OutputStream for WasapiStream {
    fn description(&self) -> &str {
        &self.description
    }

    fn write(&mut self, samples: &[i32]) -> anyhow::Result<usize> {
        if self.shared {
            return self.write_shared(samples);
        }
        let room = self.buffer_frames - self.staged.len() / self.channels;
        let frames = room.min(samples.len() / self.channels);
        self.staged
            .extend_from_slice(&samples[..frames * self.channels]);
        if self.staged.len() == self.buffer_frames * self.channels {
            self.submit(false)?;
        }
        Ok(frames)
    }

    fn set_paused(&mut self, paused: bool) -> anyhow::Result<()> {
        if !self.started {
            return Ok(());
        }
        if paused {
            self.endpoint().client.stop_stream()?;
        } else {
            self.endpoint().client.start_stream()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        if self.shared {
            // The buffer may hold samples even before the stream started.
            if self.started {
                self.endpoint().client.stop_stream()?;
                self.started = false;
            }
            self.endpoint().client.reset_stream()?;
            return Ok(());
        }
        self.staged.clear();
        if self.started {
            self.endpoint().client.stop_stream()?;
            self.started = false;
            self.reconnect()?;
        }
        Ok(())
    }

    fn drain(&mut self) -> anyhow::Result<()> {
        if self.shared {
            return self.drain_shared();
        }
        if !self.staged.is_empty() {
            // Pad the last partial buffer with digital silence.
            self.staged.resize(self.buffer_frames * self.channels, 0);
            self.submit(false)?;
        }
        if self.started {
            // One silent buffer pushes the last real one through the
            // device; once it is requested, the real audio has played.
            self.submit(true)?;
            let _ = self.endpoint().event.wait_for_event(EVENT_TIMEOUT_MS);
            self.endpoint().client.stop_stream()?;
            self.endpoint().client.reset_stream()?;
            self.started = false;
        }
        Ok(())
    }

    fn delay_frames(&self) -> u64 {
        if self.shared {
            let padding = self.endpoint().client.get_current_padding().unwrap_or(0);
            return u64::from(padding);
        }
        let in_device = if self.started { self.buffer_frames } else { 0 };
        (self.staged.len() / self.channels + in_device) as u64
    }
}

impl Drop for WasapiStream {
    fn drop(&mut self) {
        if self.started
            && let Some(endpoint) = &self.endpoint
        {
            let _ = endpoint.client.stop_stream();
        }
    }
}
