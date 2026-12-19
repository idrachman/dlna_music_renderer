use std::{
    fs,
    net::Ipv4Addr,
    path::{Path, PathBuf},
};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use crate::renderer::validate_friendly_name;

/// Environment variable that overrides where the settings file lives.
const CONFIG_PATH_ENV: &str = "DLNA_RENDERER_TOML_CONFIG_FILE_PATH";
const DEFAULT_CONFIG_DIR: &str = "dlna_music_renderer";
const DEFAULT_CONFIG_FILE: &str = "renderer.toml";

pub const DEFAULT_FRIENDLY_NAME: &str = concat!("DLNA Music Renderer ", env!("CARGO_PKG_VERSION"));
pub const DEFAULT_HTTP_PORT: u16 = 49494;

/// Settings persisted in `renderer.toml`.
///
/// The UUID is generated once and then kept, so control points recognise the
/// renderer as the same device across restarts.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// The name shown in control point apps. Changes at runtime are written
    /// back to this file.
    pub friendly_name: String,
    /// Empty when the file has none (as in the installer's template), so
    /// loading generates one and saves it instead of inventing a new one
    /// on every start.
    #[serde(default)]
    pub uuid: String,
    /// Port for the UPnP description, control and eventing endpoints.
    pub http_port: u16,
    /// LAN address to advertise. When unset, the address of the interface
    /// that routes to the SSDP multicast group is used.
    pub advertise_ip: Option<Ipv4Addr>,
    /// Audio output. Kept last: TOML tables must follow plain values.
    pub audio: AudioConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            friendly_name: DEFAULT_FRIENDLY_NAME.to_owned(),
            uuid: Uuid::new_v4().to_string(),
            http_port: DEFAULT_HTTP_PORT,
            advertise_ip: None,
            audio: AudioConfig::default(),
        }
    }
}

/// Which audio API drives the output device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioBackend {
    /// Windows. Exclusive mode (bit-perfect) unless `[audio] exclusive` is
    /// off, which goes through the Windows mixer.
    Wasapi,
    /// Windows, ASIO driver. Requires building with `--features asio`.
    Asio,
    /// Linux. Use a `hw:` device for bit-perfect output.
    Alsa,
    /// macOS CoreAudio output.
    CoreAudio,
}

impl Default for AudioBackend {
    fn default() -> Self {
        if cfg!(windows) {
            Self::Wasapi
        } else if cfg!(target_os = "macos") {
            Self::CoreAudio
        } else {
            Self::Alsa
        }
    }
}

impl AudioBackend {
    /// How this backend holds `device` (`None` is the system default) when
    /// exclusive mode is asked for. ASIO and CoreAudio are always exclusive,
    /// and ALSA goes by the device name. WASAPI can be switched to shared
    /// mode by `[audio] exclusive`; see [`AudioConfig::access`].
    pub fn device_access(self, device: Option<&str>) -> DeviceAccess {
        match self {
            Self::Wasapi | Self::Asio | Self::CoreAudio => DeviceAccess::Exclusive,
            Self::Alsa => match device {
                Some(name) if name.starts_with("hw:") => DeviceAccess::Exclusive,
                Some(name) if name.starts_with("plughw:") => DeviceAccess::ExclusiveMayConvert,
                _ => DeviceAccess::Shared,
            },
        }
    }

    /// The value written in `renderer.toml`.
    pub fn config_name(self) -> &'static str {
        match self {
            Self::Wasapi => "wasapi",
            Self::Asio => "asio",
            Self::Alsa => "alsa",
            Self::CoreAudio => "coreaudio",
        }
    }
}

/// How a backend holds an output device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceAccess {
    Exclusive,
    /// ALSA's `plughw:`: the card is held, but ALSA may change the sample
    /// format on the way to it.
    ExclusiveMayConvert,
    Shared,
}

impl DeviceAccess {
    pub fn label(self) -> &'static str {
        match self {
            Self::Exclusive => "Exclusive",
            Self::ExclusiveMayConvert => "Exclusive, may convert",
            Self::Shared => "Shared",
        }
    }
}

/// `[audio]` section of `renderer.toml`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub backend: AudioBackend,
    /// Output device: a WASAPI device's friendly name, an ASIO driver name,
    /// or an ALSA PCM name such as `hw:CARD=DAC,DEV=0`. Unset means the
    /// system default device. Run with `--list-devices` to see the names.
    pub output_device: Option<String>,
    /// Send DSD tracks as DoP (DSD over PCM). Off by default: turn on only
    /// for a DAC with DoP support. Has no effect while WASAPI is in shared
    /// mode: see [`AudioConfig::dop_enabled`].
    pub dop: bool,
    /// WASAPI only: hold the device exclusively (bit-perfect). On by
    /// default. Off plays through the Windows mixer, which may resample,
    /// mix in other sounds and apply the volume slider. The other backends
    /// ignore it.
    pub exclusive: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            backend: AudioBackend::default(),
            output_device: None,
            dop: false,
            exclusive: true,
        }
    }
}

impl AudioConfig {
    /// True when WASAPI is set to shared mode, where DoP cannot work: the
    /// Windows mixer would turn the DoP stream into noise.
    pub fn is_wasapi_shared(&self) -> bool {
        self.backend == AudioBackend::Wasapi && !self.exclusive
    }

    /// Whether DSD tracks are accepted: the DoP switch is on and the device
    /// is not WASAPI in shared mode.
    pub fn dop_enabled(&self) -> bool {
        self.dop && !self.is_wasapi_shared()
    }

    /// The DoP setting as one line for the terminal.
    pub fn dop_status(&self) -> &'static str {
        if self.dop_enabled() {
            "DSD over PCM (DoP): On"
        } else if self.dop {
            "DSD over PCM (DoP): Off (requires Exclusive mode with WASAPI)"
        } else {
            "DSD over PCM (DoP): Off"
        }
    }

    /// How the saved output device is held.
    pub fn access(&self) -> DeviceAccess {
        if self.is_wasapi_shared() {
            return DeviceAccess::Shared;
        }
        self.backend.device_access(self.output_device.as_deref())
    }

    /// Exclusive mode as one line for the terminal.
    pub fn exclusive_status(&self) -> &'static str {
        match self.access() {
            DeviceAccess::Exclusive => "Exclusive mode: On",
            DeviceAccess::ExclusiveMayConvert => "Exclusive mode: On, may convert",
            DeviceAccess::Shared => "Exclusive mode: Off (not bit-perfect)",
        }
    }
}

impl Config {
    /// `dlna_music_renderer\renderer.toml` in the per-user settings folder,
    /// unless overridden by `DLNA_RENDERER_TOML_CONFIG_FILE_PATH`. The folder
    /// must be writable, since renames made at runtime are saved there.
    pub fn default_path() -> anyhow::Result<PathBuf> {
        if let Some(path) = std::env::var_os(CONFIG_PATH_ENV) {
            return Ok(PathBuf::from(path));
        }
        Ok(user_config_dir()?
            .join(DEFAULT_CONFIG_DIR)
            .join(DEFAULT_CONFIG_FILE))
    }

    /// Loads the settings file, creating it with defaults when it is missing
    /// and repairing any values that are unusable.
    pub fn load_or_create(path: &Path) -> anyhow::Result<Self> {
        let (mut config, mut dirty) = match fs::read_to_string(path) {
            Ok(text) => {
                let config: Config =
                    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
                (config, false)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                info!(path = %path.display(), "creating new renderer settings file");
                (Config::default(), true)
            }
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        };

        if config.uuid.is_empty() {
            info!("no device UUID in settings, generating one");
            config.uuid = Uuid::new_v4().to_string();
            dirty = true;
        } else if Uuid::parse_str(&config.uuid).is_err() {
            warn!(uuid = %config.uuid, "invalid device UUID in settings, generating a new one");
            config.uuid = Uuid::new_v4().to_string();
            dirty = true;
        }

        match validate_friendly_name(&config.friendly_name) {
            Ok(name) if name != config.friendly_name => {
                config.friendly_name = name;
                dirty = true;
            }
            Ok(_) => {}
            Err(error) => {
                warn!(%error, "invalid friendly name in settings, using the default");
                config.friendly_name = DEFAULT_FRIENDLY_NAME.to_owned();
                dirty = true;
            }
        }

        // Keep any backend this build supports (e.g. ASIO on Windows); only
        // one from another platform or build falls back to the default.
        let platform_backend = AudioBackend::default();
        if !crate::audio::available_backends().contains(&config.audio.backend) {
            warn!(
                from = config.audio.backend.config_name(),
                to = platform_backend.config_name(),
                "audio backend is not available for this platform; using the platform default"
            );
            config.audio.backend = platform_backend;
            config.audio.output_device = None;
            dirty = true;
        }

        if dirty {
            config.save(path)?;
        }
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let text = toml::to_string_pretty(self).context("serialising renderer settings")?;
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }
}

/// `%LOCALAPPDATA%`, where the Windows installer places the settings file.
#[cfg(windows)]
fn user_config_dir() -> anyhow::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .with_context(|| {
            format!("LOCALAPPDATA is not set; set {CONFIG_PATH_ENV} to the settings file path")
        })
}

/// `$XDG_CONFIG_HOME`, or `~/.config` when it is unset or empty, as the XDG
/// Base Directory spec requires.
#[cfg(not(windows))]
fn user_config_dir() -> anyhow::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".config"))
        .with_context(|| {
            format!("HOME is not set; set {CONFIG_PATH_ENV} to the settings file path")
        })
}

#[cfg(test)]
mod tests {
    use super::{AudioBackend, Config, DeviceAccess};

    #[test]
    fn only_wasapi_can_turn_exclusive_mode_off() {
        for backend in ["coreaudio", "asio"] {
            let config: Config = toml::from_str(&format!(
                "[audio]\nbackend = \"{backend}\"\nexclusive = false\n"
            ))
            .unwrap();
            assert_eq!(config.audio.access(), DeviceAccess::Exclusive, "{backend}");
        }
        let config: Config =
            toml::from_str("[audio]\nbackend = \"wasapi\"\nexclusive = false\n").unwrap();
        assert_eq!(config.audio.access(), DeviceAccess::Shared);
    }

    #[test]
    fn exclusive_is_on_unless_the_file_turns_it_off() {
        let missing: Config = toml::from_str("[audio]\nbackend = \"wasapi\"\n").unwrap();
        assert!(missing.audio.exclusive);
        assert!(Config::default().audio.exclusive);
        assert_eq!(missing.audio.access(), DeviceAccess::Exclusive);
    }

    // The Windows mixer would turn a DoP stream into noise.
    #[test]
    fn dop_needs_exclusive_mode_with_wasapi() {
        let shared: Config =
            toml::from_str("[audio]\nbackend = \"wasapi\"\ndop = true\nexclusive = false\n")
                .unwrap();
        assert!(!shared.audio.dop_enabled());
        let exclusive: Config =
            toml::from_str("[audio]\nbackend = \"wasapi\"\ndop = true\n").unwrap();
        assert!(exclusive.audio.dop_enabled());
        // Other backends ignore the exclusive setting.
        let asio: Config =
            toml::from_str("[audio]\nbackend = \"asio\"\ndop = true\nexclusive = false\n").unwrap();
        assert!(asio.audio.dop_enabled());
    }

    #[test]
    fn exclusive_is_reported_as_the_backend_actually_behaves() {
        use AudioBackend::{Alsa, Asio, CoreAudio, Wasapi};
        use DeviceAccess::{Exclusive, ExclusiveMayConvert, Shared};
        assert_eq!(CoreAudio.device_access(None), Exclusive);
        assert_eq!(Wasapi.device_access(None), Exclusive);
        assert_eq!(Asio.device_access(None), Exclusive);
        // ALSA is exclusive when it talks to the card directly, and `plughw:`
        // can change the sample format on the way.
        assert_eq!(Alsa.device_access(Some("hw:CARD=DAC,DEV=0")), Exclusive);
        assert_eq!(Alsa.device_access(Some("plughw:0,0")), ExclusiveMayConvert);
        assert_eq!(Alsa.device_access(Some("default")), Shared);
        assert_eq!(Alsa.device_access(None), Shared);
        assert_eq!(ExclusiveMayConvert.label(), "Exclusive, may convert");
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let config: Config = toml::from_str("friendly_name = \"Den\"").unwrap();
        assert_eq!(config.friendly_name, "Den");
        assert_eq!(config.http_port, super::DEFAULT_HTTP_PORT);
        // Left for load_or_create to generate and save.
        assert_eq!(config.uuid, "");
    }

    #[test]
    fn creates_and_reloads_settings_file() {
        let path = std::env::temp_dir().join(format!("renderer-{}.toml", uuid::Uuid::new_v4()));
        let created = Config::load_or_create(&path).unwrap();
        let reloaded = Config::load_or_create(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(created.uuid, reloaded.uuid);
        assert_eq!(reloaded.friendly_name, super::DEFAULT_FRIENDLY_NAME);
    }

    /// The installer ships a template without a UUID, so each installation
    /// must generate its own on first run and keep it.
    #[test]
    fn generates_and_saves_a_uuid_when_the_file_has_none() {
        let path = std::env::temp_dir().join(format!("renderer-{}.toml", uuid::Uuid::new_v4()));
        let template = include_str!("../Installers/Windows/renderer.template.toml");
        assert!(
            !template.contains("uuid ="),
            "the template must not ship a UUID"
        );
        std::fs::write(&path, template).unwrap();
        let first = Config::load_or_create(&path).unwrap();
        let second = Config::load_or_create(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();

        assert!(uuid::Uuid::parse_str(&first.uuid).is_ok());
        assert_eq!(first.uuid, second.uuid);
        assert!(saved.contains(&first.uuid));
    }

    /// A supported non-default backend and its device survive a restart.
    #[cfg(all(windows, feature = "asio"))]
    #[test]
    fn keeps_asio_backend_and_device() {
        let path = std::env::temp_dir().join(format!("renderer-{}.toml", uuid::Uuid::new_v4()));
        let text = "uuid = \"b53cbc75-a675-47ba-b0db-85948da00cf6\"

[audio]
backend = \"asio\"
output_device = \"Some ASIO Driver\"
";
        std::fs::write(&path, text).unwrap();

        let config = Config::load_or_create(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(config.audio.backend, super::AudioBackend::Asio);
        assert_eq!(
            config.audio.output_device.as_deref(),
            Some("Some ASIO Driver")
        );
        assert!(saved.contains("asio"));
    }

    /// DoP is noise on a DAC without it, so it has to be asked for.
    #[test]
    fn dop_is_off_unless_the_file_turns_it_on() {
        let missing: Config = toml::from_str("[audio]").unwrap();
        assert!(!missing.audio.dop);
        assert!(!Config::default().audio.dop);

        let on: Config = toml::from_str("[audio]\ndop = true").unwrap();
        assert!(on.audio.dop);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn migrates_linux_backend_and_device_to_macos_default() {
        let path = std::env::temp_dir().join(format!("renderer-{}.toml", uuid::Uuid::new_v4()));
        std::fs::write(
            &path,
            r#"
[audio]
backend = "alsa"
output_device = "hw:CARD=DAC,DEV=0"
"#,
        )
        .unwrap();

        let config = Config::load_or_create(&path).unwrap();
        assert_eq!(config.audio.backend, super::AudioBackend::CoreAudio);
        assert_eq!(config.audio.output_device, None);
        std::fs::remove_file(&path).unwrap();
    }
}
