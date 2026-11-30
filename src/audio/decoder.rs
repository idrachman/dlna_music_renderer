//! Audio decoding to MSB-aligned interleaved `i32` samples.
//!
//! DSD files (DSF, DSDIFF) go to [`DsdDecoder`], which sends them as DoP;
//! everything else goes to Symphonia.

use std::io::Read;

use anyhow::{Context, anyhow, bail};
use symphonia::core::{
    codecs::{
        CodecParameters,
        audio::{
            AudioCodecId, AudioDecoder, AudioDecoderOptions,
            well_known::{CODEC_ID_AAC, CODEC_ID_MP3, CODEC_ID_VORBIS},
        },
    },
    errors::Error as SymphoniaError,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType, probe::Hint},
    io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions, SeekBuffered},
    meta::MetadataOptions,
    units::Time,
};
use tracing::warn;

use super::{
    dsd_decoder::{self, DsdDecoder},
    format::{StreamFormat, sample_rate_label},
};

const DEFAULT_DECODED_BITS_PER_SAMPLE: u16 = 24;

fn decoded_bits_per_sample(codec: AudioCodecId, bits_per_sample: Option<u32>) -> u16 {
    match codec {
        CODEC_ID_AAC | CODEC_ID_MP3 | CODEC_ID_VORBIS => DEFAULT_DECODED_BITS_PER_SAMPLE,
        _ => bits_per_sample
            .and_then(|bits| u16::try_from(bits).ok())
            .unwrap_or(DEFAULT_DECODED_BITS_PER_SAMPLE),
    }
}

/// Decodes one track, whatever its format.
pub struct TrackDecoder {
    inner: Inner,
}

enum Inner {
    Pcm(SymphoniaDecoder),
    Dsd(DsdDecoder),
}

impl TrackDecoder {
    /// Identifies the stream and prepares a decoder for it. Unsupported
    /// streams fail here.
    pub fn open(
        source: Box<dyn MediaSource>,
        mime_type: Option<&str>,
        uri: &str,
    ) -> anyhow::Result<Self> {
        let mut stream = MediaSourceStream::new(source, MediaSourceStreamOptions::default());
        // Sniff the magic number, then rewind within the stream's own
        // buffer: seeking the source back would cost a new HTTP request.
        let mut magic = [0u8; 4];
        let sniffed = stream.read_exact(&mut magic).is_ok();
        stream.seek_buffered_rev(if sniffed { magic.len() } else { 0 });

        let inner = if sniffed && dsd_decoder::is_dsd(&magic) {
            Inner::Dsd(DsdDecoder::open(stream)?)
        } else {
            Inner::Pcm(SymphoniaDecoder::open(stream, mime_type, uri)?)
        };
        Ok(Self { inner })
    }

    pub fn format(&self) -> StreamFormat {
        match &self.inner {
            Inner::Pcm(decoder) => decoder.format(),
            Inner::Dsd(decoder) => decoder.format(),
        }
    }

    pub fn duration_seconds(&self) -> Option<u64> {
        match &self.inner {
            Inner::Pcm(decoder) => decoder.duration_seconds(),
            Inner::Dsd(decoder) => decoder.duration_seconds(),
        }
    }

    /// What is being played, for display: e.g. `FLAC 16-bit 44.1 kHz`.
    pub fn description(&self) -> String {
        match &self.inner {
            Inner::Pcm(decoder) => decoder.description(),
            Inner::Dsd(decoder) => decoder.description(),
        }
    }

    /// Decodes the next block of interleaved samples; `None` at the end.
    pub fn next_block(&mut self) -> anyhow::Result<Option<&[i32]>> {
        match &mut self.inner {
            Inner::Pcm(decoder) => decoder.next_block(),
            Inner::Dsd(decoder) => decoder.next_block(),
        }
    }

    /// Seeks to `seconds`. Returns the position reached.
    pub fn seek(&mut self, seconds: u64) -> anyhow::Result<u64> {
        match &mut self.inner {
            Inner::Pcm(decoder) => decoder.seek(seconds),
            Inner::Dsd(decoder) => decoder.seek(seconds),
        }
    }

    /// For gapless DoP: continue the DoP marker sequence where `previous`
    /// left it, so the DAC sees one unbroken stream. Does nothing for PCM.
    pub fn continue_after(&mut self, previous: &TrackDecoder) {
        if let (Inner::Dsd(next), Inner::Dsd(previous)) = (&mut self.inner, &previous.inner) {
            next.set_dop_phase(previous.dop_phase());
        }
    }
}

struct SymphoniaDecoder {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    format: StreamFormat,
    duration_seconds: Option<u64>,
    samples: Vec<i32>,
    /// Frames still to drop after an accurate seek, which lands on the
    /// packet containing the target rather than on the target itself.
    skip_frames: u64,
}

impl SymphoniaDecoder {
    /// Probes the container and prepares a decoder for its first audio track.
    ///
    /// Symphonia's supported codecs and container formats are compiled in
    /// (see Cargo.toml), so unsupported streams fail here.
    fn open(
        stream: MediaSourceStream<'static>,
        mime_type: Option<&str>,
        uri: &str,
    ) -> anyhow::Result<Self> {
        let mut hint = Hint::new();
        if let Some(mime) = mime_type {
            hint.mime_type(mime);
        }
        if let Some(extension) = extension_of(uri) {
            hint.with_extension(extension);
        }

        let reader = symphonia::default::get_probe()
            .probe(
                &hint,
                stream,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .context("probing the audio stream")?;

        let track = reader
            .default_track(TrackType::Audio)
            .ok_or_else(|| anyhow!("the stream has no audio track"))?;
        let Some(CodecParameters::Audio(params)) = &track.codec_params else {
            bail!("the audio track has no codec parameters");
        };
        let sample_rate = params
            .sample_rate
            .ok_or_else(|| anyhow!("the stream does not declare a sample rate"))?;
        let channels = params
            .channels
            .as_ref()
            .map(|channels| channels.count())
            .ok_or_else(|| anyhow!("the stream does not declare a channel layout"))?;
        // These codecs decode to f32, so use its 24-bit mantissa precision
        // instead of a container's sample-size field, which may be 32.
        let bits_per_sample = decoded_bits_per_sample(params.codec, params.bits_per_sample);
        let duration_seconds = track
            .num_frames
            .map(|frames| frames / u64::from(sample_rate));
        let track_id = track.id;

        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .context("no decoder for this codec")?;

        Ok(Self {
            reader,
            decoder,
            track_id,
            format: StreamFormat::pcm(
                sample_rate,
                u16::try_from(channels).context("too many channels")?,
                bits_per_sample,
            ),
            duration_seconds,
            samples: Vec::new(),
            skip_frames: 0,
        })
    }

    fn format(&self) -> StreamFormat {
        self.format
    }

    fn duration_seconds(&self) -> Option<u64> {
        self.duration_seconds
    }

    fn description(&self) -> String {
        let codec = self.decoder.codec_info().short_name;
        let rate = sample_rate_label(self.format.sample_rate);
        match codec {
            // Lossy codecs have no bit depth of their own.
            "aac" | "mp1" | "mp2" | "mp3" => format!("{} {rate}", codec.to_uppercase()),
            "vorbis" => format!("Vorbis {rate}"),
            _ => {
                let name = if codec.starts_with("pcm") {
                    "PCM".to_owned()
                } else {
                    codec.to_uppercase()
                };
                format!("{name} {}-bit {rate}", self.format.bits_per_sample)
            }
        }
    }

    fn next_block(&mut self) -> anyhow::Result<Option<&[i32]>> {
        loop {
            let packet = match self.reader.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(None),
                // Some demuxers report the end of the stream as an EOF error.
                Err(SymphoniaError::IoError(error))
                    if error.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(None);
                }
                Err(error) => return Err(error).context("reading the stream"),
            };
            if packet.track_id != self.track_id {
                continue;
            }

            let block = match self.decoder.decode(&packet) {
                Ok(block) => block,
                // A corrupt frame is skipped, as other players do.
                Err(SymphoniaError::DecodeError(reason)) => {
                    warn!(reason, "skipping undecodable frame");
                    continue;
                }
                Err(error) => return Err(error).context("decoding"),
            };

            let spec = block.spec();
            if spec.rate() != self.format.sample_rate
                || spec.channels().count() != usize::from(self.format.channels)
            {
                bail!("the stream changed format mid-track");
            }

            // 16- and 24-bit samples convert to i32 by a left shift, which
            // keeps them bit-exact and MSB-aligned.
            block.copy_to_vec_interleaved::<i32>(&mut self.samples);

            let channels = usize::from(self.format.channels);
            let frames = (self.samples.len() / channels) as u64;
            if self.skip_frames >= frames {
                self.skip_frames -= frames;
                continue;
            }
            let skip = std::mem::take(&mut self.skip_frames) as usize * channels;
            return Ok(Some(&self.samples[skip..]));
        }
    }

    /// Seeks to `seconds`, sample-accurately. Returns the position reached.
    fn seek(&mut self, seconds: u64) -> anyhow::Result<u64> {
        let time = Time::try_new(i64::try_from(seconds)?, 0)
            .ok_or_else(|| anyhow!("seek target out of range"))?;
        let seeked = self
            .reader
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: Some(self.track_id),
                },
            )
            .context("seeking")?;
        self.decoder.reset();
        // Symphonia timestamps count frames, so the difference is the number
        // of frames to discard before the target.
        self.skip_frames =
            u64::try_from(seeked.required_ts.get() - seeked.actual_ts.get()).unwrap_or(0);
        Ok(seconds)
    }
}

fn extension_of(uri: &str) -> Option<&str> {
    let path = uri.split(['?', '#']).next()?;
    let file = path.rsplit('/').next()?;
    file.rsplit_once('.').map(|(_, extension)| extension)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{TrackDecoder, decoded_bits_per_sample};
    use symphonia::core::codecs::audio::well_known::{CODEC_ID_AAC, CODEC_ID_FLAC, CODEC_ID_MP3};

    /// Builds a minimal AIFF file: 16-bit stereo PCM.
    fn aiff(sample_rate: u16, frames: &[[i16; 2]]) -> Vec<u8> {
        let mut ssnd = vec![0u8; 8]; // offset + block size
        for frame in frames {
            for sample in frame {
                ssnd.extend_from_slice(&sample.to_be_bytes());
            }
        }

        let mut comm = Vec::new();
        comm.extend_from_slice(&2u16.to_be_bytes()); // channels
        comm.extend_from_slice(&(frames.len() as u32).to_be_bytes());
        comm.extend_from_slice(&16u16.to_be_bytes()); // bits
        // Sample rate as an 80-bit extended float.
        let exponent = 16383 + 15 - sample_rate.leading_zeros() as u16;
        let mantissa = (u64::from(sample_rate)) << (63 - (15 - sample_rate.leading_zeros()));
        comm.extend_from_slice(&exponent.to_be_bytes());
        comm.extend_from_slice(&mantissa.to_be_bytes());

        let mut body = b"AIFF".to_vec();
        for (id, chunk) in [(b"COMM", comm), (b"SSND", ssnd)] {
            body.extend_from_slice(id);
            body.extend_from_slice(&(chunk.len() as u32).to_be_bytes());
            body.extend_from_slice(&chunk);
        }
        let mut file = b"FORM".to_vec();
        file.extend_from_slice(&(body.len() as u32).to_be_bytes());
        file.extend_from_slice(&body);
        file
    }

    #[test]
    fn decodes_aiff_bit_exactly() {
        let frames: Vec<[i16; 2]> = (0..4410)
            .map(|i| [(i * 7) as i16, -((i * 13) as i16)])
            .collect();
        let file = aiff(44_100, &frames);
        let mut decoder =
            TrackDecoder::open(Box::new(Cursor::new(file)), Some("audio/aiff"), "x.aiff").unwrap();

        let format = decoder.format();
        assert_eq!(format.sample_rate, 44_100);
        assert_eq!(format.channels, 2);
        assert_eq!(format.bits_per_sample, 16);
        assert_eq!(decoder.description(), "PCM 16-bit 44.1 kHz");

        let mut decoded = Vec::new();
        while let Some(block) = decoder.next_block().unwrap() {
            decoded.extend_from_slice(block);
        }
        let expected: Vec<i32> = frames
            .iter()
            .flatten()
            .map(|&sample| i32::from(sample) << 16)
            .collect();
        assert_eq!(decoded, expected);
    }

    #[test]
    fn uses_decoded_precision_for_float_codecs_and_preserves_lossless_depth() {
        assert_eq!(decoded_bits_per_sample(CODEC_ID_MP3, None), 24);
        assert_eq!(decoded_bits_per_sample(CODEC_ID_MP3, Some(32)), 24);
        assert_eq!(decoded_bits_per_sample(CODEC_ID_AAC, Some(32)), 24);
        assert_eq!(decoded_bits_per_sample(CODEC_ID_FLAC, Some(24)), 24);
        assert_eq!(decoded_bits_per_sample(CODEC_ID_FLAC, Some(32)), 32);
    }
}
