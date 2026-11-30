//! DSD streams (DSF and DSDIFF files), sent to the DAC as DoP.
//!
//! DSF and DSDIFF hold raw 1-bit DSD. The headers are parsed straight from
//! the stream (no temporary file), and the audio is packed as DoP (DSD over
//! PCM): each frame carries 16 DSD bits per channel in the low 16 bits of a
//! 24-bit word whose top byte is a marker alternating 0x05 / 0xFA. The frames
//! travel through the normal PCM path at the DSD rate / 16 (176.4 kHz for
//! DSD64), and a DoP-capable DAC recognises the markers and plays DSD. That
//! only works if every bit arrives unchanged, which the output path already
//! guarantees.
//!
//! DST-compressed DSDIFF (common in SACD rips) is not supported.

use std::io::{self, Read, Seek, SeekFrom};

use anyhow::{Context, bail, ensure};
use symphonia::core::io::{MediaSource, MediaSourceStream};

use super::format::{StreamFormat, dsd_rate_label};

/// DSD's idle pattern, used to pad a channel to a whole DoP frame.
const DSD_SILENCE: u8 = 0x69;
const DOP_MARKERS: [u32; 2] = [0x05, 0xFA];
/// DSD bytes per channel in one DoP frame.
const BYTES_PER_DOP_FRAME: usize = 2;
/// Bytes per channel read at a time from DSDIFF, which has no block structure.
const DFF_READ_BYTES_PER_CHANNEL: usize = 4096;
/// Largest header chunk read into memory; real ones are a few hundred bytes.
const MAX_HEADER_CHUNK: u64 = 1 << 20;

/// Whether a stream starting with `magic` is DSF or DSDIFF.
pub fn is_dsd(magic: &[u8; 4]) -> bool {
    magic == b"DSD " || magic == b"FRM8"
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// DSF: each channel's bytes come in turn, `block_size` at a time.
    Planar { block_size: usize },
    /// DSDIFF: one byte for each channel in turn.
    Interleaved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header {
    layout: Layout,
    channels: u16,
    /// DSD bits per second per channel (2 822 400 for DSD64).
    dsd_rate: u32,
    /// Bits are stored least significant first (normal for DSF).
    lsb_first: bool,
    /// Stream offset of the first audio byte.
    data_start: u64,
    /// Audio bytes per channel, excluding DSF block padding.
    bytes_per_channel: u64,
}

pub struct DsdDecoder {
    stream: MediaSourceStream<'static>,
    header: Header,
    /// Bytes per channel taken from the stream so far.
    position: u64,
    /// Bytes per channel to drop from the next read, after a seek into the
    /// middle of a DSF block.
    skip: usize,
    /// The last read, as it came from the stream.
    raw: Vec<u8>,
    /// Per channel, MSB-first bytes not yet packed (at most one is left
    /// over between reads, when a read ends mid-frame).
    pending: Vec<Vec<u8>>,
    /// Index into [`DOP_MARKERS`] for the next frame.
    marker: usize,
    samples: Vec<i32>,
}

impl DsdDecoder {
    /// Parses the header of a DSF or DSDIFF stream. `stream` must be at its
    /// start.
    pub fn open(mut stream: MediaSourceStream<'static>) -> anyhow::Result<Self> {
        let mut magic = [0u8; 4];
        stream
            .read_exact(&mut magic)
            .context("reading the DSD header")?;
        let mut header = match &magic {
            b"DSD " => read_dsf_header(&mut stream),
            b"FRM8" => read_dff_header(&mut stream),
            _ => bail!("not a DSF or DSDIFF stream"),
        }?;

        ensure!(header.channels > 0, "the DSD stream has no channels");
        ensure!(
            header.dsd_rate > 0 && header.dsd_rate % 16 == 0,
            "unsupported DSD rate: {} Hz",
            header.dsd_rate
        );
        // Trust the file's real length over its header, for files cut short.
        if let Some(length) = stream.byte_len() {
            let available = length.saturating_sub(header.data_start) / u64::from(header.channels);
            header.bytes_per_channel = header.bytes_per_channel.min(available);
        }

        let channels = usize::from(header.channels);
        Ok(Self {
            stream,
            header,
            position: 0,
            skip: 0,
            raw: Vec::new(),
            pending: vec![Vec::new(); channels],
            marker: 0,
            samples: Vec::new(),
        })
    }

    /// The DoP stream: 24-bit words at the DSD rate / 16.
    pub fn format(&self) -> StreamFormat {
        StreamFormat {
            sample_rate: self.header.dsd_rate / 16,
            channels: self.header.channels,
            bits_per_sample: 24,
            dop: true,
        }
    }

    /// For display: e.g. `DSF DSD64 DoP` or `DFF DSD128 DoP`.
    pub fn description(&self) -> String {
        let container = match self.header.layout {
            Layout::Planar { .. } => "DSF",
            Layout::Interleaved => "DFF",
        };
        format!("{container} {} DoP", dsd_rate_label(self.header.dsd_rate))
    }

    pub fn duration_seconds(&self) -> Option<u64> {
        Some(self.header.bytes_per_channel * 8 / u64::from(self.header.dsd_rate))
    }

    /// Where the DoP marker sequence stands, so that the next track can carry
    /// it on without a break when played gaplessly.
    pub fn dop_phase(&self) -> usize {
        self.marker
    }

    pub fn set_dop_phase(&mut self, phase: usize) {
        self.marker = phase % DOP_MARKERS.len();
    }

    /// Decodes the next block of interleaved DoP samples (MSB-aligned
    /// 24-bit, as everywhere in the pipeline); `None` at the end.
    pub fn next_block(&mut self) -> anyhow::Result<Option<&[i32]>> {
        loop {
            let remaining = self.header.bytes_per_channel - self.position;
            if remaining == 0 {
                if self.pending[0].is_empty() {
                    return Ok(None);
                }
                // An odd byte count leaves half a frame; finish it with silence.
                for channel in &mut self.pending {
                    channel.resize(BYTES_PER_DOP_FRAME, DSD_SILENCE);
                }
            } else {
                self.read(remaining)?;
            }

            self.pack();
            if !self.samples.is_empty() {
                return Ok(Some(&self.samples));
            }
        }
    }

    /// Reads the next stretch of audio into `pending`.
    fn read(&mut self, remaining: u64) -> anyhow::Result<()> {
        let channels = usize::from(self.header.channels);
        let lsb_first = self.header.lsb_first;
        let take = |byte: u8| if lsb_first { byte.reverse_bits() } else { byte };

        match self.header.layout {
            Layout::Planar { block_size } => {
                // Every block is stored whole, padded at the end of the
                // track, but the last channel's padding need not be read.
                let valid = usize::try_from(remaining).map_or(block_size, |r| r.min(block_size));
                self.raw.resize((channels - 1) * block_size + valid, 0);
                self.stream
                    .read_exact(&mut self.raw)
                    .context("reading DSD audio")?;
                for (channel, pending) in self.pending.iter_mut().enumerate() {
                    let start = channel * block_size;
                    let bytes = &self.raw[start + self.skip..start + valid];
                    pending.extend(bytes.iter().map(|&byte| take(byte)));
                }
                self.position += valid as u64;
            }
            Layout::Interleaved => {
                let valid = usize::try_from(remaining).map_or(DFF_READ_BYTES_PER_CHANNEL, |r| {
                    r.min(DFF_READ_BYTES_PER_CHANNEL)
                });
                self.raw.resize(valid * channels, 0);
                self.stream
                    .read_exact(&mut self.raw)
                    .context("reading DSD audio")?;
                for frame in self.raw.chunks_exact(channels).skip(self.skip) {
                    for (pending, &byte) in self.pending.iter_mut().zip(frame) {
                        pending.push(take(byte));
                    }
                }
                self.position += valid as u64;
            }
        }
        self.skip = 0;
        Ok(())
    }

    /// Packs every whole frame in `pending` into `samples`.
    fn pack(&mut self) {
        self.samples.clear();
        let frames = self.pending[0].len() / BYTES_PER_DOP_FRAME;
        self.samples
            .reserve(frames * usize::from(self.header.channels));
        for frame in 0..frames {
            let marker = DOP_MARKERS[self.marker];
            self.marker = (self.marker + 1) % DOP_MARKERS.len();
            for channel in &self.pending {
                let older = u32::from(channel[frame * 2]);
                let newer = u32::from(channel[frame * 2 + 1]);
                let word = (marker << 16) | (older << 8) | newer;
                // Carried MSB-aligned, like any 24-bit sample.
                self.samples.push((word << 8) as i32);
            }
        }
        for channel in &mut self.pending {
            channel.drain(..frames * BYTES_PER_DOP_FRAME);
        }
    }

    /// Seeks to `seconds`. Returns the position reached.
    pub fn seek(&mut self, seconds: u64) -> anyhow::Result<u64> {
        let header = self.header;
        let target =
            (seconds.saturating_mul(u64::from(header.dsd_rate)) / 8).min(header.bytes_per_channel);
        // Stay on a frame boundary.
        let target = target - target % BYTES_PER_DOP_FRAME as u64;
        let channels = u64::from(header.channels);

        let (offset, position) = match header.layout {
            Layout::Planar { block_size } => {
                let block_start = target - target % block_size as u64;
                (block_start * channels, block_start)
            }
            Layout::Interleaved => (target * channels, target),
        };
        self.stream
            .seek(SeekFrom::Start(header.data_start + offset))
            .context("seeking")?;
        self.position = position;
        self.skip = usize::try_from(target - position)?;
        for channel in &mut self.pending {
            channel.clear();
        }
        // `marker` is left as it is: the DAC sees one unbroken DoP stream.
        Ok(target * 8 / u64::from(header.dsd_rate))
    }
}

/// DSF: a 28-byte `DSD ` chunk, a `fmt ` chunk, then the `data` chunk.
/// Little-endian throughout. The magic has already been read.
fn read_dsf_header(stream: &mut impl Read) -> anyhow::Result<Header> {
    let dsd_chunk_size = read_u64_le(stream)?;
    ensure!(dsd_chunk_size == 28, "malformed DSF header");
    skip(stream, 16)?; // file size, metadata offset

    let fmt_id = read_id(stream)?;
    ensure!(&fmt_id == b"fmt ", "malformed DSF header: no fmt chunk");
    let fmt_size = read_u64_le(stream)?;
    ensure!(
        (52..=MAX_HEADER_CHUNK).contains(&fmt_size),
        "malformed DSF fmt chunk"
    );
    let mut fmt = vec![0u8; usize::try_from(fmt_size)? - 12];
    stream.read_exact(&mut fmt)?;
    let u32_at = |at: usize| u32::from_le_bytes(fmt[at..at + 4].try_into().unwrap());
    let format_id = u32_at(4);
    let channels = u32_at(12);
    let dsd_rate = u32_at(16);
    let bits_per_sample = u32_at(20);
    let sample_count = u64::from_le_bytes(fmt[24..32].try_into().unwrap());
    let block_size = u32_at(32);
    ensure!(format_id == 0, "unsupported DSF format {format_id}");
    let lsb_first = match bits_per_sample {
        1 => true,
        8 => false,
        other => bail!("unsupported DSF bits per sample: {other}"),
    };
    ensure!(block_size > 0, "malformed DSF fmt chunk: zero block size");

    let data_id = read_id(stream)?;
    ensure!(&data_id == b"data", "malformed DSF header: no data chunk");
    let data_size = read_u64_le(stream)?;
    let channels = u16::try_from(channels).context("too many channels")?;
    let stored_per_channel = data_size.saturating_sub(12) / u64::from(channels.max(1));

    Ok(Header {
        layout: Layout::Planar {
            block_size: usize::try_from(block_size)?,
        },
        channels,
        dsd_rate,
        lsb_first,
        data_start: 28 + fmt_size + 12,
        bytes_per_channel: sample_count.div_ceil(8).min(stored_per_channel),
    })
}

/// DSDIFF: an IFF-style `FRM8` form of big-endian chunks; the `PROP` chunk
/// describes the audio and the `DSD ` chunk holds it. The magic has already
/// been read.
fn read_dff_header(stream: &mut impl Read) -> anyhow::Result<Header> {
    skip(stream, 8)?; // form size
    ensure!(&read_id(stream)? == b"DSD ", "not a DSDIFF stream");
    let mut offset: u64 = 16;
    let mut channels = None;
    let mut dsd_rate = None;

    loop {
        let id = read_id(stream).context("DSDIFF stream has no audio")?;
        let size = read_u64_be(stream)?;
        offset += 12;
        match &id {
            b"PROP" => {
                ensure!(size <= MAX_HEADER_CHUNK, "malformed DSDIFF property chunk");
                let mut prop = vec![0u8; usize::try_from(size)?];
                stream.read_exact(&mut prop)?;
                parse_dff_properties(&prop, &mut channels, &mut dsd_rate)?;
            }
            b"DSD " => {
                let channels = channels.context("DSDIFF stream does not declare its channels")?;
                let dsd_rate = dsd_rate.context("DSDIFF stream does not declare its rate")?;
                return Ok(Header {
                    layout: Layout::Interleaved,
                    channels,
                    dsd_rate,
                    lsb_first: false,
                    data_start: offset,
                    bytes_per_channel: size / u64::from(channels.max(1)),
                });
            }
            b"DST " => bail!("DST-compressed DSDIFF is not supported"),
            _ => skip(stream, size)?,
        }
        // Chunks are padded to an even length.
        if size & 1 == 1 {
            skip(stream, 1)?;
        }
        offset += size + (size & 1);
    }
}

fn parse_dff_properties(
    prop: &[u8],
    channels: &mut Option<u16>,
    dsd_rate: &mut Option<u32>,
) -> anyhow::Result<()> {
    ensure!(prop.starts_with(b"SND "), "malformed DSDIFF property chunk");
    let mut rest = &prop[4..];
    while rest.len() >= 12 {
        let id = &rest[..4];
        let size = usize::try_from(u64::from_be_bytes(rest[4..12].try_into().unwrap()))?;
        let body = rest
            .get(12..12 + size)
            .context("malformed DSDIFF property chunk")?;
        match id {
            b"FS  " if size >= 4 => {
                *dsd_rate = Some(u32::from_be_bytes(body[..4].try_into().unwrap()));
            }
            b"CHNL" if size >= 2 => {
                *channels = Some(u16::from_be_bytes(body[..2].try_into().unwrap()));
            }
            b"CMPR" if size >= 4 => {
                if &body[..4] != b"DSD " {
                    bail!(
                        "compressed DSDIFF ({}) is not supported",
                        String::from_utf8_lossy(&body[..4]).trim()
                    );
                }
            }
            _ => {}
        }
        let padded = size + (size & 1);
        rest = rest.get(12 + padded..).unwrap_or_default();
    }
    Ok(())
}

fn read_id(stream: &mut impl Read) -> io::Result<[u8; 4]> {
    let mut id = [0u8; 4];
    stream.read_exact(&mut id)?;
    Ok(id)
}

fn read_u64_le(stream: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    stream.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_u64_be(stream: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    stream.read_exact(&mut bytes)?;
    Ok(u64::from_be_bytes(bytes))
}

/// Skips `len` bytes by reading them, which works on streams that cannot seek.
fn skip(stream: &mut impl Read, len: u64) -> io::Result<()> {
    let skipped = io::copy(&mut stream.take(len), &mut io::sink())?;
    if skipped < len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};

    use super::{DOP_MARKERS, DSD_SILENCE, DsdDecoder};
    use crate::audio::decoder::TrackDecoder;

    const DSD64: u32 = 2_822_400;

    fn stream(file: Vec<u8>) -> MediaSourceStream<'static> {
        MediaSourceStream::new(
            Box::new(Cursor::new(file)),
            MediaSourceStreamOptions::default(),
        )
    }

    /// Per-channel test signal, MSB-first, distinct for every byte and channel.
    fn signal(channels: usize, bytes: usize) -> Vec<Vec<u8>> {
        (0..channels)
            .map(|ch| (0..bytes).map(|i| (i * 7 + ch * 101 + 3) as u8).collect())
            .collect()
    }

    /// A DSF file holding `channels` (given MSB-first; stored LSB-first).
    fn dsf(channels: &[Vec<u8>], block_size: usize) -> Vec<u8> {
        let bytes = channels[0].len();
        let mut data = Vec::new();
        for block in 0..bytes.div_ceil(block_size) {
            for channel in channels {
                for i in 0..block_size {
                    let byte = channel.get(block * block_size + i);
                    data.push(byte.map_or(0, |byte| byte.reverse_bits()));
                }
            }
        }
        let mut fmt = Vec::new();
        fmt.extend(1u32.to_le_bytes()); // version
        fmt.extend(0u32.to_le_bytes()); // format: raw DSD
        fmt.extend(2u32.to_le_bytes()); // channel type
        fmt.extend((channels.len() as u32).to_le_bytes());
        fmt.extend(DSD64.to_le_bytes());
        fmt.extend(1u32.to_le_bytes()); // bits per sample: LSB first
        fmt.extend((bytes as u64 * 8).to_le_bytes()); // samples per channel
        fmt.extend((block_size as u32).to_le_bytes());
        fmt.extend(0u32.to_le_bytes()); // reserved

        let mut file = b"DSD ".to_vec();
        file.extend(28u64.to_le_bytes());
        file.extend(0u64.to_le_bytes()); // file size, unused
        file.extend(0u64.to_le_bytes()); // metadata offset
        file.extend(b"fmt ");
        file.extend((fmt.len() as u64 + 12).to_le_bytes());
        file.extend(fmt);
        file.extend(b"data");
        file.extend((data.len() as u64 + 12).to_le_bytes());
        file.extend(data);
        file
    }

    fn chunk(out: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
        out.extend(id);
        out.extend((body.len() as u64).to_be_bytes());
        out.extend(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
    }

    /// A DSDIFF file holding `channels`, with compression type `compression`.
    fn dff(channels: &[Vec<u8>], compression: &[u8; 4]) -> Vec<u8> {
        let data: Vec<u8> = (0..channels[0].len())
            .flat_map(|i| channels.iter().map(move |channel| channel[i]))
            .collect();
        let mut prop = b"SND ".to_vec();
        chunk(&mut prop, b"FS  ", &DSD64.to_be_bytes());
        let mut chnl = (channels.len() as u16).to_be_bytes().to_vec();
        for _ in channels {
            chnl.extend(b"C000");
        }
        chunk(&mut prop, b"CHNL", &chnl);
        // Type, then an empty name: an odd size, so the chunk is padded.
        let mut cmpr = compression.to_vec();
        cmpr.push(0);
        chunk(&mut prop, b"CMPR", &cmpr);

        let mut body = b"DSD ".to_vec();
        chunk(&mut body, b"FVER", &0x0105_0000u32.to_be_bytes());
        chunk(&mut body, b"COMT", b"odd"); // unknown chunk, odd size
        chunk(&mut body, b"PROP", &prop);
        chunk(&mut body, b"DSD ", &data);
        let mut file = b"FRM8".to_vec();
        file.extend((body.len() as u64).to_be_bytes());
        file.extend(body);
        file
    }

    /// The DoP stream for `channels`, worked out independently of the decoder.
    fn dop(channels: &[Vec<u8>], first_marker: usize) -> Vec<i32> {
        let frames = channels[0].len().div_ceil(2);
        let mut out = Vec::new();
        for frame in 0..frames {
            let marker = DOP_MARKERS[(first_marker + frame) % 2];
            for channel in channels {
                let older = u32::from(channel[frame * 2]);
                let newer = u32::from(*channel.get(frame * 2 + 1).unwrap_or(&DSD_SILENCE));
                out.push((((marker << 16) | (older << 8) | newer) << 8) as i32);
            }
        }
        out
    }

    fn decode_all(decoder: &mut DsdDecoder) -> Vec<i32> {
        let mut out = Vec::new();
        while let Some(block) = decoder.next_block().unwrap() {
            out.extend_from_slice(block);
        }
        out
    }

    #[test]
    fn dsf_becomes_dop_across_blocks_and_padding() {
        // 21 bytes in blocks of 8: three blocks, the last one padded, and an
        // odd byte count, so the final frame is completed with silence.
        let signal = signal(2, 21);
        let mut decoder = DsdDecoder::open(stream(dsf(&signal, 8))).unwrap();

        let format = decoder.format();
        assert_eq!(format.sample_rate, 176_400);
        assert_eq!(format.channels, 2);
        assert_eq!(format.bits_per_sample, 24);
        assert!(format.dop);
        assert_eq!(format.to_string(), "DSD64 as DoP (176400 Hz, 24-bit), 2 ch");
        assert_eq!(decoder.description(), "DSF DSD64 DoP");
        assert_eq!(decode_all(&mut decoder), dop(&signal, 0));
    }

    #[test]
    fn dsdiff_becomes_dop_across_reads() {
        // More than one read's worth, with an odd byte count.
        let signal = signal(2, 4096 + 5);
        let mut decoder = DsdDecoder::open(stream(dff(&signal, b"DSD "))).unwrap();
        assert_eq!(decoder.format().sample_rate, 176_400);
        assert_eq!(decoder.description(), "DFF DSD64 DoP");
        assert_eq!(decode_all(&mut decoder), dop(&signal, 0));
    }

    #[test]
    fn mono_dsdiff_is_supported() {
        let signal = signal(1, 10);
        let mut decoder = DsdDecoder::open(stream(dff(&signal, b"DSD "))).unwrap();
        assert_eq!(decoder.format().channels, 1);
        assert_eq!(decode_all(&mut decoder), dop(&signal, 0));
    }

    #[test]
    fn seeking_lands_on_the_right_byte_in_both_layouts() {
        // Just over 1 s of DSD64: 352 800 bytes per channel per second.
        let signal = signal(2, 352_800 + 9_000);
        let tail: Vec<Vec<u8>> = signal.iter().map(|ch| ch[352_800..].to_vec()).collect();

        for file in [dsf(&signal, 4096), dff(&signal, b"DSD ")] {
            let mut decoder = DsdDecoder::open(stream(file)).unwrap();
            assert_eq!(decoder.duration_seconds(), Some(1));
            assert_eq!(decoder.seek(1).unwrap(), 1);
            assert_eq!(decode_all(&mut decoder), dop(&tail, 0));
        }
    }

    #[test]
    fn seeking_past_the_end_ends_the_track() {
        let mut decoder = DsdDecoder::open(stream(dsf(&signal(2, 100), 8))).unwrap();
        decoder.seek(60).unwrap();
        assert!(decoder.next_block().unwrap().is_none());
    }

    #[test]
    fn dst_compressed_dsdiff_is_refused() {
        let error = DsdDecoder::open(stream(dff(&signal(2, 8), b"DST ")))
            .err()
            .unwrap();
        assert!(error.to_string().contains("not supported"), "{error:#}");
    }

    #[test]
    fn track_decoder_routes_dsd_and_continues_the_marker_gaplessly() {
        // 6 bytes: three frames, so the next frame needs the second marker.
        let first_signal = signal(2, 6);
        let second_signal = signal(2, 4);
        let open =
            |file: Vec<u8>| TrackDecoder::open(Box::new(Cursor::new(file)), None, "x").unwrap();

        let mut first = open(dsf(&first_signal, 8));
        assert!(first.format().dop);
        let mut out = Vec::new();
        while let Some(block) = first.next_block().unwrap() {
            out.extend_from_slice(block);
        }
        assert_eq!(out, dop(&first_signal, 0));

        let mut second = open(dff(&second_signal, b"DSD "));
        second.continue_after(&first);
        let block = second.next_block().unwrap().unwrap().to_vec();
        assert_eq!(block, dop(&second_signal, 1));
    }
}
