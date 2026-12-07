//! Stream formats and the bit-exact packing of samples into device buffers.
//!
//! Decoded audio travels through the player as interleaved `i32` samples,
//! MSB-aligned: a 16-bit sample `x` is carried as `x << 16`, a 24-bit one as
//! `x << 8`. Packing to any device layout with at least as many valid bits
//! as the source is then a pure shift, so no information is lost.

use std::fmt;

/// The decoded stream, as it comes from the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamFormat {
    pub sample_rate: u32,
    pub channels: u16,
    /// Significant bits per sample in the source (16, 24, ...).
    pub bits_per_sample: u16,
    /// The samples are DSD packed as DoP (DSD over PCM): 24-bit words at
    /// the DSD rate / 16, which a DoP-capable DAC turns back into DSD. They
    /// must reach the DAC bit-exactly, and must never be spliced onto PCM
    /// of the same rate.
    pub dop: bool,
}

impl StreamFormat {
    pub fn pcm(sample_rate: u32, channels: u16, bits_per_sample: u16) -> Self {
        Self {
            sample_rate,
            channels,
            bits_per_sample,
            dop: false,
        }
    }
}

impl fmt::Display for StreamFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.dop {
            // Each DoP frame carries 16 DSD bits per channel, so DSD64
            // (64 × 44.1 kHz) travels at 176.4 kHz.
            let multiple = u64::from(self.sample_rate) * 16 / 44_100;
            return write!(
                f,
                "DSD{multiple} as DoP ({} Hz, 24-bit), {} ch",
                self.sample_rate, self.channels
            );
        }
        write!(
            f,
            "{} Hz, {}-bit, {} ch",
            self.sample_rate, self.bits_per_sample, self.channels
        )
    }
}

/// `44100` -> `44.1 kHz`, `96000` -> `96 kHz`.
pub fn sample_rate_label(hz: u32) -> String {
    let khz = format!("{:.3}", f64::from(hz) / 1000.0);
    format!("{} kHz", khz.trim_end_matches('0').trim_end_matches('.'))
}

/// `2822400` -> `DSD64`, `5644800` -> `DSD128`, and so on: the DSD rate as
/// a multiple of 44.1 kHz. Rates outside that family are shown in MHz.
pub fn dsd_rate_label(rate: u32) -> String {
    if rate.is_multiple_of(44_100) {
        format!("DSD{}", rate / 44_100)
    } else {
        format!("DSD {:.4} MHz", f64::from(rate) / 1e6)
    }
}

/// How one sample is stored in a device buffer. All layouts are little-endian.
#[cfg(any(windows, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceSample {
    /// 16-bit.
    S16,
    /// 24-bit packed into 3 bytes.
    S24Packed,
    /// 24 valid bits in the top of a 32-bit container (WASAPI 32/24).
    S24In32High,
    /// 24 valid bits in the bottom of a 32-bit container (ALSA `S24_LE`).
    S24In32Low,
    /// 32-bit.
    S32,
}

#[cfg(any(windows, target_os = "linux"))]
impl DeviceSample {
    /// Preference order when choosing a device layout: the source's own
    /// width first, then wider containers.
    pub const PREFERENCE: [DeviceSample; 5] = [
        DeviceSample::S16,
        DeviceSample::S24In32High,
        DeviceSample::S24In32Low,
        DeviceSample::S24Packed,
        DeviceSample::S32,
    ];

    pub fn container_bytes(self) -> usize {
        match self {
            Self::S16 => 2,
            Self::S24Packed => 3,
            Self::S24In32High | Self::S24In32Low | Self::S32 => 4,
        }
    }

    pub fn valid_bits(self) -> u16 {
        match self {
            Self::S16 => 16,
            Self::S24Packed | Self::S24In32High | Self::S24In32Low => 24,
            Self::S32 => 32,
        }
    }

    /// Whether every bit of a `source_bits`-bit stream survives this layout.
    pub fn is_lossless_for(self, source_bits: u16) -> bool {
        self.valid_bits() >= source_bits
    }

    /// Appends `samples` (MSB-aligned) to `out` in this layout.
    pub fn pack(self, samples: &[i32], out: &mut Vec<u8>) {
        out.reserve(samples.len() * self.container_bytes());
        match self {
            Self::S16 => {
                for &s in samples {
                    out.extend_from_slice(&((s >> 16) as i16).to_le_bytes());
                }
            }
            Self::S24Packed => {
                for &s in samples {
                    out.extend_from_slice(&(s >> 8).to_le_bytes()[..3]);
                }
            }
            Self::S24In32High => {
                for &s in samples {
                    out.extend_from_slice(&(s & !0xff).to_le_bytes());
                }
            }
            Self::S24In32Low => {
                for &s in samples {
                    out.extend_from_slice(&(s >> 8).to_le_bytes());
                }
            }
            Self::S32 => {
                for &s in samples {
                    out.extend_from_slice(&s.to_le_bytes());
                }
            }
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
impl fmt::Display for DeviceSample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::S16 => "16-bit",
            Self::S24Packed => "24-bit packed",
            Self::S24In32High => "24-bit in 32 (high)",
            Self::S24In32Low => "24-bit in 32 (low)",
            Self::S32 => "32-bit",
        })
    }
}

#[cfg(test)]
mod tests {
    #[cfg(any(windows, target_os = "linux"))]
    use super::DeviceSample;
    use super::{dsd_rate_label, sample_rate_label};

    #[test]
    fn sample_rates_are_shown_in_khz_without_trailing_zeros() {
        assert_eq!(sample_rate_label(44_100), "44.1 kHz");
        assert_eq!(sample_rate_label(96_000), "96 kHz");
        assert_eq!(sample_rate_label(176_400), "176.4 kHz");
        assert_eq!(sample_rate_label(11_025), "11.025 kHz");
    }

    #[test]
    fn dsd_rates_are_named_by_their_multiple_of_44_1_khz() {
        assert_eq!(dsd_rate_label(2_822_400), "DSD64");
        assert_eq!(dsd_rate_label(5_644_800), "DSD128");
        assert_eq!(dsd_rate_label(11_289_600), "DSD256");
        assert_eq!(dsd_rate_label(22_579_200), "DSD512");
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn packed(layout: DeviceSample, sample: i32) -> Vec<u8> {
        let mut out = Vec::new();
        layout.pack(&[sample], &mut out);
        out
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn sixteen_bit_source_is_preserved_in_every_layout() {
        let source: i16 = -12_345;
        let carried = (source as i32) << 16;

        assert_eq!(packed(DeviceSample::S16, carried), source.to_le_bytes());
        assert_eq!(
            packed(DeviceSample::S24Packed, carried),
            &((source as i32) << 8).to_le_bytes()[..3]
        );
        assert_eq!(
            packed(DeviceSample::S24In32High, carried),
            carried.to_le_bytes()
        );
        assert_eq!(
            packed(DeviceSample::S24In32Low, carried),
            ((source as i32) << 8).to_le_bytes()
        );
        assert_eq!(packed(DeviceSample::S32, carried), carried.to_le_bytes());
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn twenty_four_bit_source_is_preserved() {
        let source: i32 = -0x12_3456; // fits in 24 bits
        let carried = source << 8;

        assert_eq!(
            packed(DeviceSample::S24Packed, carried),
            &source.to_le_bytes()[..3]
        );
        assert_eq!(
            packed(DeviceSample::S24In32Low, carried),
            source.to_le_bytes()
        );
        assert_eq!(
            packed(DeviceSample::S24In32High, carried),
            carried.to_le_bytes()
        );
        assert!(!DeviceSample::S16.is_lossless_for(24));
        assert!(DeviceSample::S24Packed.is_lossless_for(24));
    }
}
