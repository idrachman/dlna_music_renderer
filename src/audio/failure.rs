//! Why playback failed, in words a listener can act on.
//!
//! Backends and the player raise a [`PlaybackError`] where they know what
//! went wrong, inside the usual `anyhow` error. [`describe`] finds it again
//! for the Now Playing page; any other error is shown as it is.

use std::fmt;

use super::format::{StreamFormat, dsd_rate_label, sample_rate_label};
#[cfg(any(windows, test))]
use super::output::RateSupport;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaybackError {
    /// The device does not take the track's sample rate.
    RateNotSupported {
        device: String,
        format: StreamFormat,
        /// The highest rate the device does take, when known.
        highest: Option<u32>,
    },
    /// The device takes the rate, but not enough bits per sample.
    BitDepthNotSupported {
        device: String,
        format: StreamFormat,
        /// The most bits the device takes, when known.
        highest: Option<u16>,
    },
    ChannelsNotSupported {
        device: String,
        channels: u16,
    },
    /// The device refused the format, for no reason that could be narrowed down.
    FormatNotSupported {
        device: String,
        format: StreamFormat,
    },
    /// Another application holds the device in exclusive mode.
    DeviceInUse {
        device: String,
    },
    DeviceNotFound {
        device: String,
    },
    /// The file could not be opened or is in a format this renderer cannot play.
    UnsupportedFile {
        reason: String,
    },
    /// The media server could not be reached or refused the request.
    MediaServer {
        reason: String,
    },
}

impl fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RateNotSupported {
                device,
                format,
                highest: Some(highest),
            } => write!(
                f,
                "{device} accepts up to {}; this track needs {} ({})",
                sample_rate_label(*highest),
                sample_rate_label(format.sample_rate),
                stream_kind(format)
            ),
            Self::RateNotSupported {
                device,
                format,
                highest: None,
            } => write!(
                f,
                "{device} does not accept {} ({})",
                sample_rate_label(format.sample_rate),
                stream_kind(format)
            ),
            Self::BitDepthNotSupported {
                device,
                format,
                highest,
            } => {
                let needs = if format.dop {
                    format!("DoP needs {}-bit samples", format.bits_per_sample)
                } else {
                    format!("this track is {}-bit", format.bits_per_sample)
                };
                match highest {
                    Some(highest) => write!(
                        f,
                        "{device} accepts at most {highest}-bit at {}; {needs}",
                        sample_rate_label(format.sample_rate)
                    ),
                    None => write!(
                        f,
                        "{device} does not accept {}-bit at {}",
                        format.bits_per_sample,
                        sample_rate_label(format.sample_rate)
                    ),
                }
            }
            Self::ChannelsNotSupported { device, channels } => {
                write!(f, "{device} cannot play {channels} channels")
            }
            Self::FormatNotSupported { device, format } => write!(
                f,
                "{device} cannot play {} {} bit-perfectly",
                sample_rate_label(format.sample_rate),
                stream_kind(format)
            ),
            Self::DeviceInUse { device } => write!(
                f,
                "{device} is in use by another application in exclusive mode"
            ),
            Self::DeviceNotFound { device } => write!(f, "{device} was not found"),
            Self::UnsupportedFile { reason } => write!(f, "Cannot play this file: {reason}"),
            Self::MediaServer { reason } => write!(f, "Media server problem: {reason}"),
        }
    }
}

impl std::error::Error for PlaybackError {}

/// `DSD256 over DoP` or `24-bit PCM`.
fn stream_kind(format: &StreamFormat) -> String {
    if format.dop {
        format!("{} over DoP", dsd_rate_label(format.sample_rate * 16))
    } else {
        format!("{}-bit PCM", format.bits_per_sample)
    }
}

/// The message for the Now Playing page: the [`PlaybackError`] if one was
/// raised, otherwise the error as it reads in the log.
pub fn describe(error: &anyhow::Error) -> String {
    // `anyhow`'s own downcast looks through every layer of added context.
    error.downcast_ref::<PlaybackError>().map_or_else(
        || format!("Playback failed: {error:#}"),
        PlaybackError::to_string,
    )
}

/// Works out why a device refused `format`, from what it says it accepts
/// (`supported`, as probed in stereo). Used by WASAPI, which only says
/// "unsupported".
#[cfg(any(windows, test))]
pub fn classify_refusal(
    device: &str,
    format: StreamFormat,
    supported: &[RateSupport],
) -> PlaybackError {
    let device = device.to_owned();
    if supported.is_empty() {
        return PlaybackError::FormatNotSupported { device, format };
    }
    match supported
        .iter()
        .find(|support| support.sample_rate == format.sample_rate)
    {
        None => PlaybackError::RateNotSupported {
            device,
            format,
            highest: supported.iter().map(|support| support.sample_rate).max(),
        },
        Some(support)
            if !support
                .bits
                .iter()
                .any(|&bits| bits >= format.bits_per_sample) =>
        {
            PlaybackError::BitDepthNotSupported {
                device,
                format,
                highest: support.bits.iter().copied().max(),
            }
        }
        // The rate and depth are fine in stereo, so the channel count is the
        // likely cause.
        Some(_) if format.channels != 2 => PlaybackError::ChannelsNotSupported {
            device,
            channels: format.channels,
        },
        Some(_) => PlaybackError::FormatNotSupported { device, format },
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::{PlaybackError, classify_refusal, describe};
    use crate::audio::{format::StreamFormat, output::RateSupport};

    const DEVICE: &str = "Speakers (Realtek(R) Audio)";

    /// A device that takes 16 and 24 bits at 44.1 to 192 kHz.
    fn up_to_192k() -> Vec<RateSupport> {
        [44_100, 48_000, 88_200, 96_000, 176_400, 192_000]
            .into_iter()
            .map(|sample_rate| RateSupport {
                sample_rate,
                bits: vec![16, 24],
            })
            .collect()
    }

    fn dop(sample_rate: u32) -> StreamFormat {
        StreamFormat {
            sample_rate,
            channels: 2,
            bits_per_sample: 24,
            dop: true,
        }
    }

    #[test]
    fn a_dsd_rate_above_the_device_maximum_is_named() {
        let error = classify_refusal(DEVICE, dop(705_600), &up_to_192k());
        assert_eq!(
            error.to_string(),
            "Speakers (Realtek(R) Audio) accepts up to 192 kHz; \
             this track needs 705.6 kHz (DSD256 over DoP)"
        );
    }

    #[test]
    fn a_pcm_rate_above_the_device_maximum_is_named() {
        let error = classify_refusal(DEVICE, StreamFormat::pcm(352_800, 2, 24), &up_to_192k());
        assert_eq!(
            error.to_string(),
            "Speakers (Realtek(R) Audio) accepts up to 192 kHz; \
             this track needs 352.8 kHz (24-bit PCM)"
        );
    }

    #[test]
    fn a_bit_depth_the_device_lacks_is_named() {
        let error = classify_refusal(DEVICE, StreamFormat::pcm(96_000, 2, 32), &up_to_192k());
        assert_eq!(
            error.to_string(),
            "Speakers (Realtek(R) Audio) accepts at most 24-bit at 96 kHz; this track is 32-bit"
        );
    }

    #[test]
    fn a_supported_rate_and_depth_point_to_the_channel_count() {
        let error = classify_refusal(DEVICE, StreamFormat::pcm(44_100, 1, 16), &up_to_192k());
        assert_eq!(
            error,
            PlaybackError::ChannelsNotSupported {
                device: DEVICE.to_owned(),
                channels: 1
            }
        );
    }

    #[test]
    fn without_probe_results_the_refusal_stays_general() {
        let error = classify_refusal(DEVICE, dop(176_400), &[]);
        assert_eq!(
            error.to_string(),
            "Speakers (Realtek(R) Audio) cannot play 176.4 kHz DSD64 over DoP bit-perfectly"
        );
    }

    #[test]
    fn describe_finds_the_reason_under_added_context() {
        // Two layers, as a backend refusal has by the time it reaches the player.
        let error = anyhow::Error::new(PlaybackError::DeviceInUse {
            device: DEVICE.to_owned(),
        })
        .context("opening Speakers in exclusive mode")
        .context("opening the audio device");
        assert_eq!(
            describe(&error),
            "Speakers (Realtek(R) Audio) is in use by another application in exclusive mode"
        );

        let other = Err::<(), _>(std::io::Error::other("boom"))
            .context("decoding")
            .unwrap_err();
        assert_eq!(describe(&other), "Playback failed: decoding: boom");
    }
}
