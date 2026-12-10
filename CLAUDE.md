# CLAUDE.md

## Bit-perfect output

Audio reaches the device unchanged: no resampling, mixing, dithering or volume
scaling. If a device can't play a stream as it is, the renderer reports an
error instead of converting it.

## DSD

DSD (DSF, DFF) is only sent as DoP, controlled by `[audio] dop` in
`renderer.toml` (default `false`). When off, DSD tracks are refused and the
control point gets UPnP error 714, "DSD as DoP not supported". When on, a DAC
without DoP support (such as onboard Realtek) plays white noise; the renderer
cannot detect this.

## DSD-to-PCM conversion: considered, intentionally NOT built

Do not build this unless the user asks for it. It would let PCM-only devices
play DSD, but it is not bit-perfect, which is the point of this renderer.

The approach considered, in case it is revisited:

- **Converter in Rust, inside the app**, next to the DoP packing in
  `src/audio/dsd_decoder.rs`: low-pass filter the 1-bit stream (cutoff about
  30-40 kHz), downsample, apply gain, dither to 24-bit.
- **Setting:** Off / DoP / Convert to PCM, opt-in, with Now Playing showing
  that the track is being converted (e.g. `DSF DSD64 → PCM 176.4 kHz`).
- **Options:** output rate 88.2, 176.4 (suggested default) or 352.8 kHz; gain
  0 dB (suggested default) or +6 dB, which can clip loud peaks.
- **Tests:** convert a generated DSD tone and check pitch, level and noise;
  check seeking and gapless playback, since the filter keeps state between
  blocks.

Alternatives rejected: FFmpeg (an extra dependency on every platform, and
awkward seeking and gapless playback); hosting a VST plug-in (VST processes
only PCM, so it cannot do the conversion).
