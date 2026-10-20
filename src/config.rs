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
const DEFAULT_CONFIG_FILE: &str = "renderer.toml";

pub const DEFAULT_FRIENDLY_NAME: &str = "Default Rust DLNA Renderer";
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
    /// Windows, exclusive mode (bit-perfect).
    Wasapi,
    /// Windows, ASIO driver. Requires building with `--features asio`.
    Asio,
    /// Linux. Use a `hw:` device for bit-perfect output.
    Alsa,
}

impl Default for AudioBackend {
    fn default() -> Self {
        if cfg!(windows) {
            Self::Wasapi
        } else {
            Self::Alsa
        }
    }
}

impl AudioBackend {
    /// The value written in `renderer.toml`.
    pub fn config_name(self) -> &'static str {
        match self {
            Self::Wasapi => "wasapi",
            Self::Asio => "asio",
            Self::Alsa => "alsa",
        }
    }
}

/// `[audio]` section of `renderer.toml`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub backend: AudioBackend,
    /// Output device: a WASAPI device's friendly name, an ASIO driver name,
    /// or an ALSA PCM name such as `hw:CARD=DAC,DEV=0`. Unset means the
    /// system default device. Run with `--list-devices` to see the names.
    pub output_device: Option<String>,
}

impl Config {
    /// `renderer.toml` next to the executable, so the same file is used no
    /// matter which directory the program is started from. The folder must be
    /// writable, since renames made at runtime are saved there.
    pub fn default_path() -> PathBuf {
        if let Some(path) = std::env::var_os(CONFIG_PATH_ENV) {
            return PathBuf::from(path);
        }
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join(DEFAULT_CONFIG_FILE)))
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_FILE))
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

        if Uuid::parse_str(&config.uuid).is_err() {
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

        if dirty {
            config.save(path)?;
        }
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let text = toml::to_string_pretty(self).context("serialising renderer settings")?;
        fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::Config;

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let config: Config = toml::from_str("friendly_name = \"Den\"").unwrap();
        assert_eq!(config.friendly_name, "Den");
        assert_eq!(config.http_port, super::DEFAULT_HTTP_PORT);
        assert!(uuid::Uuid::parse_str(&config.uuid).is_ok());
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
}
