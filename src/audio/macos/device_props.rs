//! CoreAudio device properties that CPAL does not expose: exclusive (hog)
//! mode, and the physical format the device is actually running at.
//!
//! All `unsafe` CoreAudio calls for these live here.

use std::{
    collections::HashMap,
    ffi::c_void,
    fmt,
    mem::size_of,
    ptr::{NonNull, null},
    sync::Mutex,
};

use anyhow::{Context, bail};
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectSetPropertyData, kAudioDevicePropertyHogMode,
    kAudioDevicePropertyStreams, kAudioHardwarePropertyTranslateUIDToDevice,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject, kAudioObjectUnknown,
    kAudioStreamPropertyAvailablePhysicalFormats, kAudioStreamPropertyPhysicalFormat,
    AudioStreamRangedDescription,
};
use objc2_core_audio_types::{
    AudioStreamBasicDescription, kAudioFormatFlagIsFloat, kAudioFormatFlagIsSignedInteger,
    kAudioFormatLinearPCM,
};
use objc2_core_foundation::CFString;
use tracing::warn;

use crate::audio::failure::PlaybackError;

/// `kAudioDevicePropertyHogMode` value meaning no process holds the device.
const NO_OWNER: i32 = -1;

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// Reads a fixed-size property value. `T` must be a plain C value (integer,
/// float or `#[repr(C)]` struct of them), for which all-zero bytes are valid.
fn get<T: Copy>(
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
    qualifier: Option<(*const c_void, u32)>,
) -> anyhow::Result<T> {
    let (qualifier_data, qualifier_size) = qualifier.unwrap_or((null(), 0));
    // SAFETY: every `T` used here is a plain C value; all-zero bytes are valid.
    let mut value: T = unsafe { std::mem::zeroed() };
    let mut size = size_of::<T>() as u32;
    // SAFETY: `value` is a valid, writable `T` and `size` is its size, so
    // CoreAudio writes at most `size` bytes into it.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            qualifier_size,
            qualifier_data,
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    if status != 0 {
        bail!("CoreAudio property read failed (OSStatus {status})");
    }
    Ok(value)
}

fn set<T: Copy>(
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
    value: T,
) -> anyhow::Result<()> {
    // SAFETY: `value` lives for the call and its size is passed with it.
    let status = unsafe {
        AudioObjectSetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            size_of::<T>() as u32,
            NonNull::from(&value).cast(),
        )
    };
    if status != 0 {
        bail!("CoreAudio property write failed (OSStatus {status})");
    }
    Ok(())
}

/// The CoreAudio device with this UID, as given by CPAL's `Device::id()`.
pub fn device_id(uid: &str) -> anyhow::Result<AudioObjectID> {
    let uid = CFString::from_str(uid);
    let uid_ref: *const CFString = &*uid;
    let device: AudioObjectID = get(
        kAudioObjectSystemObject as AudioObjectID,
        address(
            kAudioHardwarePropertyTranslateUIDToDevice,
            kAudioObjectPropertyScopeGlobal,
        ),
        Some((
            NonNull::from(&uid_ref).cast::<c_void>().as_ptr(),
            size_of::<*const CFString>() as u32,
        )),
    )
    .context("looking up the CoreAudio device")?;
    if device == kAudioObjectUnknown {
        bail!("CoreAudio device {uid} was not found");
    }
    Ok(device)
}

/// The process holding the device in hog mode, or [`NO_OWNER`].
fn hog_owner(device: AudioObjectID) -> anyhow::Result<i32> {
    get(
        device,
        address(kAudioDevicePropertyHogMode, kAudioObjectPropertyScopeGlobal),
        None,
    )
}

fn set_hog_owner(device: AudioObjectID, owner: i32) -> anyhow::Result<()> {
    set(
        device,
        address(kAudioDevicePropertyHogMode, kAudioObjectPropertyScopeGlobal),
        owner,
    )
}

/// How many open streams in this process hold each device, so that opening
/// the next track before closing the last one does not release the device.
static HOG_HOLDERS: Mutex<Option<HashMap<AudioObjectID, usize>>> = Mutex::new(None);

/// The page shows the short reason; `detail` goes to the log with it.
fn unavailable(detail: String) -> anyhow::Error {
    anyhow::anyhow!(PlaybackError::ExclusiveUnavailable).context(detail)
}

/// Exclusive (hog) mode on one device, released when dropped. While held, no
/// other process can play to the device, so nothing is mixed into our stream.
pub struct HogMode {
    device: AudioObjectID,
}

impl HogMode {
    pub fn take(device: AudioObjectID, device_label: &str) -> anyhow::Result<Self> {
        let me = std::process::id() as i32;
        let mut holders = HOG_HOLDERS.lock().unwrap();
        let holders = holders.get_or_insert_with(HashMap::new);

        let owner = hog_owner(device)?;
        if owner != NO_OWNER && owner != me {
            return Err(unavailable(format!(
                "{device_label} is being used exclusively by another app (process {owner})"
            )));
        }
        if owner != me {
            set_hog_owner(device, me).map_err(|error| {
                unavailable(format!("taking {device_label} in exclusive mode: {error:#}"))
            })?;
            let owner = hog_owner(device)?;
            if owner != me {
                return Err(unavailable(format!(
                    "{device_label} could not be taken in exclusive mode (owner is {owner})"
                )));
            }
        }
        *holders.entry(device).or_insert(0) += 1;
        Ok(Self { device })
    }
}

impl Drop for HogMode {
    fn drop(&mut self) {
        let mut holders = HOG_HOLDERS.lock().unwrap();
        let Some(holders) = holders.as_mut() else {
            return;
        };
        let Some(count) = holders.get_mut(&self.device) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            holders.remove(&self.device);
            if let Err(error) = set_hog_owner(self.device, NO_OWNER) {
                warn!(%error, "could not release exclusive mode on the CoreAudio device");
            }
        }
    }
}

/// Reads a list property, such as a device's streams or a stream's formats.
fn get_list<T: Copy>(
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
) -> anyhow::Result<Vec<T>> {
    let mut size = 0u32;
    // SAFETY: only queries the size of the list.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(object, NonNull::from(&address), 0, null(), NonNull::from(&mut size))
    };
    if status != 0 {
        bail!("CoreAudio property size read failed (OSStatus {status})");
    }
    let count = size as usize / size_of::<T>();
    let mut items: Vec<T> = Vec::with_capacity(count);
    if count == 0 {
        return Ok(items);
    }
    let mut size = (count * size_of::<T>()) as u32;
    // SAFETY: `items` has room for `count` values of `T`, which is `size`
    // bytes; CoreAudio reports in `size` how many bytes it wrote.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::new(items.as_mut_ptr()).unwrap().cast(),
        )
    };
    if status != 0 {
        bail!("CoreAudio property read failed (OSStatus {status})");
    }
    // SAFETY: CoreAudio initialised `size` bytes of plain C values.
    unsafe { items.set_len((size as usize / size_of::<T>()).min(count)) };
    Ok(items)
}

/// The device's first output stream, which carries the channels we play.
fn output_stream(device: AudioObjectID) -> anyhow::Result<AudioObjectID> {
    get_list::<AudioObjectID>(
        device,
        address(kAudioDevicePropertyStreams, kAudioObjectPropertyScopeOutput),
    )?
    .first()
    .copied()
    .context("the CoreAudio device has no output stream")
}

fn stream_physical_format(stream: AudioObjectID) -> anyhow::Result<AudioStreamBasicDescription> {
    get(
        stream,
        address(kAudioStreamPropertyPhysicalFormat, kAudioObjectPropertyScopeGlobal),
        None,
    )
}

/// The format the device's output stream sends to the hardware.
pub fn physical_format(device: AudioObjectID) -> anyhow::Result<PhysicalFormat> {
    Ok(PhysicalFormat::from(stream_physical_format(output_stream(device)?)?))
}

/// What the hardware runs at: one entry of a stream's physical formats.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhysicalFormat {
    pub sample_rate: f64,
    pub bits: u32,
    pub channels: u32,
    pub integer: bool,
}

impl From<AudioStreamBasicDescription> for PhysicalFormat {
    fn from(format: AudioStreamBasicDescription) -> Self {
        Self {
            sample_rate: format.mSampleRate,
            bits: format.mBitsPerChannel,
            channels: format.mChannelsPerFrame,
            integer: format.mFormatID == kAudioFormatLinearPCM
                && format.mFormatFlags & kAudioFormatFlagIsSignedInteger != 0
                && format.mFormatFlags & kAudioFormatFlagIsFloat == 0,
        }
    }
}

impl fmt::Display for PhysicalFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = if self.integer { "integer" } else { "float" };
        write!(
            f,
            "{} Hz {}-bit {kind}, {} ch",
            self.sample_rate, self.bits, self.channels
        )
    }
}

/// The physical format that plays `bits`-bit samples at `sample_rate` without
/// changing them: integer, the exact rate, the stream's current channel
/// count, and at least `bits` bits. The track's own depth is preferred;
/// otherwise the next larger one, which only pads each sample with zero bits.
fn choose_physical(
    available: &[PhysicalFormat],
    sample_rate: u32,
    bits: u16,
    channels: u32,
) -> Option<PhysicalFormat> {
    available
        .iter()
        .filter(|format| {
            format.integer
                && format.channels == channels
                && format.bits >= u32::from(bits)
                && (format.sample_rate - f64::from(sample_rate)).abs() < 1.0
        })
        .min_by_key(|format| format.bits)
        .copied()
}

/// Sets the device's physical format for a `bits`-bit stream at
/// `sample_rate`, so that CoreAudio's conversion from our samples keeps every
/// bit. Without this the device stays at whatever depth it was last set to
/// (e.g. 16-bit in Audio MIDI Setup), which cuts 24-bit audio and breaks DoP.
pub fn set_physical_format(
    device: AudioObjectID,
    sample_rate: u32,
    bits: u16,
    device_label: &str,
) -> anyhow::Result<PhysicalFormat> {
    let stream = output_stream(device)?;
    let current = stream_physical_format(stream)?;
    let channels = current.mChannelsPerFrame;
    let available: Vec<AudioStreamRangedDescription> = get_list(
        stream,
        address(
            kAudioStreamPropertyAvailablePhysicalFormats,
            kAudioObjectPropertyScopeGlobal,
        ),
    )?;
    // A ranged entry covers every rate in its range; list each candidate at
    // the rate we want when that rate is inside the range.
    let candidates: Vec<PhysicalFormat> = available
        .iter()
        .map(|ranged| {
            let mut format = PhysicalFormat::from(ranged.mFormat);
            let wanted = f64::from(sample_rate);
            if ranged.mSampleRateRange.mMinimum <= wanted && wanted <= ranged.mSampleRateRange.mMaximum
            {
                format.sample_rate = wanted;
            }
            format
        })
        .collect();
    let Some(chosen) = choose_physical(&candidates, sample_rate, bits, channels) else {
        bail!(
            "{device_label} has no {sample_rate} Hz integer format with {bits} bits or more, \
             so it cannot play this track bit-perfectly"
        );
    };

    let index = candidates.iter().position(|c| *c == chosen).unwrap();
    let mut asbd = available[index].mFormat;
    asbd.mSampleRate = f64::from(sample_rate);
    if PhysicalFormat::from(current) != PhysicalFormat::from(asbd) {
        set(
            stream,
            address(kAudioStreamPropertyPhysicalFormat, kAudioObjectPropertyScopeGlobal),
            asbd,
        )
        .with_context(|| format!("setting {device_label} to {chosen}"))?;
    }
    // The change is applied by the device, which can take a moment.
    for _ in 0..50 {
        let now = PhysicalFormat::from(stream_physical_format(stream)?);
        if now == chosen {
            return Ok(now);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let now = PhysicalFormat::from(stream_physical_format(stream)?);
    bail!("{device_label} did not switch to {chosen} (it runs at {now})")
}

#[cfg(test)]
mod tests {
    use super::{PhysicalFormat, choose_physical};

    fn int(sample_rate: f64, bits: u32) -> PhysicalFormat {
        PhysicalFormat { sample_rate, bits, channels: 2, integer: true }
    }

    /// The formats a Campfire Audio DAC reports: 16, 24 and 32-bit at each rate.
    fn campfire() -> Vec<PhysicalFormat> {
        let mut formats = Vec::new();
        for bits in [32, 24, 16] {
            for rate in [44_100.0, 48_000.0, 88_200.0, 96_000.0, 176_400.0, 192_000.0, 352_800.0, 384_000.0] {
                formats.push(int(rate, bits));
            }
        }
        formats
    }

    #[test]
    fn dop_gets_24_bit_at_the_dop_rate() {
        assert_eq!(choose_physical(&campfire(), 176_400, 24, 2), Some(int(176_400.0, 24)));
    }

    #[test]
    fn each_track_gets_its_own_depth_when_the_device_has_it() {
        assert_eq!(choose_physical(&campfire(), 44_100, 16, 2), Some(int(44_100.0, 16)));
        assert_eq!(choose_physical(&campfire(), 96_000, 24, 2), Some(int(96_000.0, 24)));
        assert_eq!(choose_physical(&campfire(), 192_000, 32, 2), Some(int(192_000.0, 32)));
    }

    #[test]
    fn a_missing_depth_falls_back_to_the_next_larger_one() {
        let only_32 = vec![int(44_100.0, 32)];
        assert_eq!(choose_physical(&only_32, 44_100, 16, 2), Some(int(44_100.0, 32)));
    }

    #[test]
    fn too_few_bits_a_wrong_rate_or_float_is_refused() {
        let only_16 = vec![int(176_400.0, 16)];
        assert_eq!(choose_physical(&only_16, 176_400, 24, 2), None);
        assert_eq!(choose_physical(&campfire(), 705_600, 24, 2), None);
        let float = vec![PhysicalFormat { integer: false, ..int(96_000.0, 32) }];
        assert_eq!(choose_physical(&float, 96_000, 24, 2), None);
    }
}
