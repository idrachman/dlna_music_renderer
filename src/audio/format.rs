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
}

impl fmt::Display for StreamFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} Hz, {}-bit, {} ch",
            self.sample_rate, self.bits_per_sample, self.channels
        )
    }
}

/// How one sample is stored in a device buffer. All layouts are little-endian.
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
    use super::DeviceSample;

    fn packed(layout: DeviceSample, sample: i32) -> Vec<u8> {
        let mut out = Vec::new();
        layout.pack(&[sample], &mut out);
        out
    }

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
