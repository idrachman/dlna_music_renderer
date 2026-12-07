//! Bit-perfect playback of Symphonia-supported audio streams, and of DSD
//! (DSF, DSDIFF) as DoP.
//!
//! ```text
//! HTTP ─▶ source ─▶ decoder ─▶ player ─▶ output ─▶ backend ─▶ DAC
//! ```
//!
//! `output` defines the interface every backend implements and picks one
//! from `[audio] backend`. Backends are grouped by platform: `windows`
//! (WASAPI, ASIO), `linux` (ALSA), and `macos` (CoreAudio).
//!
//! Samples are carried as MSB-aligned `i32` from decoder to device and are
//! never resampled, mixed, dithered or volume-scaled.

mod decoder;
mod dsd_decoder;
mod failure;
mod format;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod output;
mod player;
mod source;
#[cfg(windows)]
mod windows;

pub const SUPPORTED_FORMATS: &[&str] = &[
    "FLAC",
    "AIFF",
    "PCM",
    "MP3",
    "MP4 (AAC-LC, ALAC)",
    "WAV",
    "Vorbis",
    "OGG",
    "DSD: DSF, DSDIFF (as DoP)",
];

pub use output::{DeviceInfo, available_backends, list_devices};
pub use player::{Command, PlayerHandle, channel, spawn};
