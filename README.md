# DLNA Music Renderer

A bit-perfect, gapless UPnP/DLNA audio renderer for Windows, macOS and Linux, written in Rust. A purist "audiophile" renderer without a volume control. 

The renderer turns a computer connected to a DAC or sound card into a network music player. It shows up on your home network as a *media renderer*, so a DLNA control point app such as BubbleUPnP, JPlay or DLNA Music Controller can send music from a media server (MinimServer, Asset UPnP, Plex and others) to it. The renderer fetches each track over HTTP, decodes it and plays it on the chosen audio device.

Audio reaches the device **bit-perfect**: it is never resampled, mixed, dithered or volume-scaled. If a device can't play a stream exactly as it is, the renderer reports an error rather than converting the audio without telling you.  Tracks play at the resolution (such as 16bit/44.1K sample rate - CD redbook) streamed to the renderer.  Only the formats shown below are supported. DSD files are sent as DoP (DSD over PCM), which needs a DAC that supports DoP; it is off by default and turned on from the settings page.

## Features

- **Bit-perfect output** through WASAPI exclusive mode (the default) or ASIO on Windows, CoreAudio exclusive ("hog") mode on macOS, and ALSA `hw:` devices on Linux.
- **Gapless playback** via `SetNextAVTransportURI`. The next track is opened about 30 s before the current one ends. If the two tracks have the same format, the device keeps running and the next track starts with no gap.
- **Formats:** FLAC, ALAC, WAV, AIFF, PCM, MP3, AAC-LC (MP4), Ogg Vorbis, and DSD (DSF and DFF, DSD64 to DSD512) as DoP. Mono and stereo only; files with more than two channels are rejected. DST-compressed DFF is not supported.
- **Browser-based settings page** with a live *Now playing* panel showing the artist, title, duration and format, and why a track could not be played. Under it, the play queue is listed when an OpenHome control point provides it. http://localhost:49494 (default port)
- **Automatic discovery** on the network via SSDP. Renaming the renderer takes effect immediately.
- **OpenHome Product and Playlist services.** An OpenHome control point can manage a renderer-owned queue, including insertion, deletion, track selection, repeat, and shuffle. DLNA services remain available for control points that manage their own queue.

## Quick start


On startup the renderer prints its name and the address of the settings page on your console (command line), by default <http://localhost:49494>. It then appears in your control point app under that name. For every request it will show the source and status.

To list the output devices and the formats each can play bit-perfect:

```sh
dlna_music_renderer --list-devices
```

### Building The Application (Github has the source)

| Build | Command | Needs |
|---|---|---|
| Windows (WASAPI + ASIO, default) | `cargo build --release` | LLVM (`LIBCLANG_PATH`) and the Steinberg ASIO SDK (`CPAL_ASIO_DIR`). See cpal's documentation. |
| Windows, WASAPI only | `cargo build --release --no-default-features` | — |
| macOS (CoreAudio) | `cargo build --release` | Xcode Command Line Tools (`xcode-select --install`) |
| Linux (ALSA) | `cargo build --release` | ALSA development headers (`libasound2-dev` or equivalent) |

The Windows installer is built with Inno Setup from [Installers/Windows/dlna_music_renderer_install.iss](Installers/Windows/dlna_music_renderer_install.iss).

### Network ports

| Port | Protocol | Used for |
|---|---|---|
| 49494 (configurable) | TCP | UPnP device description, control (SOAP), event subscriptions, and the settings page |
| 1900 | UDP multicast | SSDP discovery |

Allow both through the firewall, or control points won't find the renderer.

## How it works

```text
 Control point app ──SOAP / GENA──┐                     ┌── Web browser
 (phone, PC)                      ▼                     ▼
                   ┌───────────────────────────────────────────┐
     SSDP ◀──────▶ │  HTTP server (axum)                        │
  (discovery)      │   upnp/  AVTransport, RenderingControl,    │
                   │          ConnectionManager                 │
                   │   frontend/  settings page + JSON API      │
                   └────────────────┬───────────────────────────┘
                                    ▼
                          renderer.rs (shared transport state)
                                    │ commands ▲ progress reports
                                    ▼          │
                          audio/player.rs (player thread)
   Media server ──HTTP──▶ source ─▶ decoder ─▶ output ─▶ WASAPI / ASIO / CoreAudio / ALSA ─▶ DAC
```

### Server side (Rust)

| Component | Files | Role |
|---|---|---|
| Startup | [src/main.rs](src/main.rs) | Loads `renderer.toml` and starts the player thread, SSDP and the HTTP server. Also handles shutdown and restarts requested from the settings page. |
| Discovery | [src/ssdp.rs](src/ssdp.rs), [src/net.rs](src/net.rs) | Announces the renderer on the network (`ssdp:alive`/`byebye`) and answers control points' `M-SEARCH` requests. |
| UPnP services | [src/upnp/](src/upnp/) | Device description XML, SOAP request handling, and the DLNA MediaRenderer and OpenHome Product/Playlist services. **AVTransport** handles what to play and play/pause/stop/seek/next-track. **ConnectionManager** advertises the formats the renderer accepts. **RenderingControl** is minimal, with no volume, which keeps output bit-perfect. GENA eventing pushes DLNA `LastChange` and OpenHome playlist property updates to subscribers. |
| Track metadata | [src/didl.rs](src/didl.rs), [src/xml.rs](src/xml.rs) | Parses the DIDL-Lite metadata the control point sends (title, artist, duration, MIME type) and checks that the format is supported. |
| Transport state | [src/renderer.rs](src/renderer.rs) | The single source of truth for what's loaded, what's queued next, the play state and the position. Every change is broadcast through a `watch` channel, so eventing, SSDP and the settings page all stay in sync. |
| Audio engine | [src/audio/](src/audio/) | `source.rs` streams the track over HTTP with 8 MB of read-ahead and supports seeking by byte range. `decoder.rs` decodes with Symphonia into MSB-aligned `i32` samples, and hands DSF and DFF files to `dsd_decoder.rs`, which packs them as DoP. `failure.rs` turns playback failures into the messages shown on the settings page. `player.rs` runs the playback thread and handles the gapless switch to the next track. `output.rs` defines the interface shared by the platform backends in `windows/` (WASAPI, ASIO), `macos/` (CoreAudio) and `linux/` (ALSA). |
| Settings | [src/config.rs](src/config.rs) | Reads and writes `renderer.toml` (see below). |

### Browser side

The settings page is a small static app in [src/frontend/](src/frontend/): `index.html`, `styles.css` and `app.js`. All three are compiled into the executable, so there are no extra files to install. It is served from the same port as the UPnP endpoints and talks to a JSON API in [src/frontend/mod.rs](src/frontend/mod.rs):

| Endpoint | Purpose |
|---|---|
| `GET /api/config` / `PUT /api/config` | Read or save the name, port, audio backend and output device |
| `GET /api/devices?backend=…` | List the output devices available for a backend |
| `GET /api/now-playing` | The current track's state, artist, title, duration, format, and the reason it failed if it did; polled every 2 s |
| `POST /api/restart` | Restart the renderer so port or audio changes take effect |

The page has four parts: renderer identity (name and port), audio output (backend and device), the *Now playing* panel, and the formats supported by this build.

## `renderer.toml`: the settings file

All settings live in one TOML file. The renderer creates it with defaults on first run, repairs invalid values on load, and saves it again when the settings page changes anything.

**Location**

- Windows: `%LOCALAPPDATA%\dlna_music_renderer\renderer.toml`
- macOS and Linux: `$XDG_CONFIG_HOME/dlna_music_renderer/renderer.toml`, or `~/.config/dlna_music_renderer/renderer.toml` if that variable is unset
- Set the environment variable `DLNA_RENDERER_TOML_CONFIG_FILE_PATH` to the full path of a different file to use that instead.

**Example**

```toml
friendly_name = "Living Room"
uuid = "00000000-0000-0000-0000-000000000000"  # placeholder; yours is generated
http_port = 49494
# advertise_ip = "192.168.1.20"

[audio]
backend = "wasapi"
output_device = "Speakers (HIFI USB AUDIO)"
```

| Key | Meaning |
|---|---|
| `friendly_name` | The name control points show. Up to 63 characters. Changes made on the settings page apply immediately and are saved here. |
| `uuid` | The renderer's permanent identity. Control points use it to recognise the renderer across restarts, so **every renderer on a network needs its own**. Don't write one yourself or copy one between machines. If the line is missing, the renderer generates a UUID on the next start and saves it to the file. This is how a new installation gets its own: the installer ships [a template](Installers/Windows/renderer.template.toml) with no `uuid`. If an invalid value is found, a new UUID replaces it. To give a renderer a new identity, delete the line and restart. |
| `http_port` | TCP port for UPnP and the settings page (default `49494`). Takes effect after a restart. |
| `advertise_ip` | Optional. The address to announce on the network. Unset means it's detected automatically; set it on machines with several network adapters. |
| `[audio] backend` | `wasapi` or `asio` on Windows, `coreaudio` on macOS, `alsa` on Linux. |
| `[audio] output_device` | The exact device name as printed by `--list-devices`, for example a WASAPI or CoreAudio device name, an ASIO driver name, or an ALSA name such as `hw:CARD=DAC,DEV=0`. Leave it out to use the system default device. On Linux, use a `hw:` device for bit-perfect output. |
| `[audio] dop` | `false` (default) refuses DSD tracks and tells the control point "DSD as DoP not supported". `true` sends them as DoP. Requires Exclusive mode with WASAPI. Settings page, under Audio output. |
| `[audio] exclusive` | WASAPI only. `true` (default): the device is held exclusively and playback is bit-perfect. `false`: plays through the Windows mixer (shared mode), which is **not bit-perfect**: Windows may resample, mixes in other sounds and applies the volume slider. DSD is refused while it is off. ASIO, CoreAudio and ALSA ignore it. Settings page, under Audio output. |

## Considered but not built: DSD-to-PCM conversion

Converting DSD to PCM would let devices without DoP support, such as onboard sound cards, play DSD files. It has **intentionally not been built, because the result is not bit-perfect**. On those devices, leave DoP off and DSD tracks are refused with an error.

If it were added, it would likely work like this:

- A converter inside the renderer that low-pass filters the DSD stream, downsamples it and dithers it to 24-bit PCM.
- An opt-in setting, with *Now playing* showing that the track is being converted.
- A choice of output rate (88.2, 176.4 or 352.8 kHz) and gain (0 or +6 dB).

## Limitations

- ASIO and CoreAudio always use the device exclusively. WASAPI does too, unless Exclusive mode is turned off (not bit-perfect). On Linux, exclusive use needs a `hw:` or `plughw:` device, and only `hw:` is bit-perfect: `plughw:` may change the sample format. The settings page labels each Linux device **Exclusive**, **Exclusive, may convert** or **Shared**, going by its name.
- No volume control. Use the DAC's or amplifier's own volume.
- A change of sample rate or bit depth between tracks needs the device reopened, which leaves a short gap. Tracks of the same format play with no gap.
- Mono and stereo only.
- The OpenHome playlist is held in memory and is cleared when the renderer restarts.
- OpenHome Time, Info, Volume, and Radio services are not implemented.

---

Copyright 2026 IMD Technology Services, LLC
