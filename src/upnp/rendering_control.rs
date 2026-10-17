//! RenderingControl:1 — volume and mute.

use super::{
    description::{ActionSpec, Direction::*, StateVariable as Var},
    eventing::EventVar,
    soap::{Request, UpnpError, parse_bool},
};
use crate::renderer::{Renderer, TransportSnapshot};

const MASTER: &str = "Master";
const FACTORY_DEFAULTS: &str = "FactoryDefaults";
const DEFAULT_VOLUME: u8 = 50;

const IID: (&str, super::description::Direction, &str) =
    ("InstanceID", In, "A_ARG_TYPE_InstanceID");
const CHANNEL: (&str, super::description::Direction, &str) = ("Channel", In, "A_ARG_TYPE_Channel");

pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        name: "ListPresets",
        args: &[IID, ("CurrentPresetNameList", Out, "PresetNameList")],
    },
    ActionSpec {
        name: "SelectPreset",
        args: &[IID, ("PresetName", In, "A_ARG_TYPE_PresetName")],
    },
    ActionSpec {
        name: "GetVolume",
        args: &[IID, CHANNEL, ("CurrentVolume", Out, "Volume")],
    },
    ActionSpec {
        name: "SetVolume",
        args: &[IID, CHANNEL, ("DesiredVolume", In, "Volume")],
    },
    ActionSpec {
        name: "GetMute",
        args: &[IID, CHANNEL, ("CurrentMute", Out, "Mute")],
    },
    ActionSpec {
        name: "SetMute",
        args: &[IID, CHANNEL, ("DesiredMute", In, "Mute")],
    },
];

pub const STATE_VARIABLES: &[Var] = &[
    Var::new("PresetNameList", "string"),
    Var::new("LastChange", "string").evented(),
    Var::new("Mute", "boolean"),
    Var::new("Volume", "ui2").range(0, 100, 1),
    Var::new("A_ARG_TYPE_Channel", "string").allowed(&[MASTER]),
    Var::new("A_ARG_TYPE_InstanceID", "ui4"),
    Var::new("A_ARG_TYPE_PresetName", "string").allowed(&[FACTORY_DEFAULTS]),
];

fn require_master(request: &Request) -> Result<(), UpnpError> {
    if request.arg("Channel")?.trim() == MASTER {
        Ok(())
    } else {
        Err(UpnpError::INVALID_ARGS)
    }
}

pub fn invoke(
    renderer: &Renderer,
    request: &Request,
) -> Result<Vec<(&'static str, String)>, UpnpError> {
    request.require_instance_zero()?;

    match request.action.as_str() {
        "ListPresets" => Ok(vec![("CurrentPresetNameList", FACTORY_DEFAULTS.to_owned())]),
        "SelectPreset" => {
            if request.arg("PresetName")?.trim() != FACTORY_DEFAULTS {
                return Err(UpnpError::INVALID_PRESET_NAME);
            }
            renderer.set_volume(DEFAULT_VOLUME);
            renderer.set_mute(false);
            Ok(Vec::new())
        }
        "GetVolume" => {
            require_master(request)?;
            Ok(vec![(
                "CurrentVolume",
                renderer.snapshot().volume.to_string(),
            )])
        }
        "SetVolume" => {
            require_master(request)?;
            let volume: u8 = request
                .arg("DesiredVolume")?
                .trim()
                .parse()
                .ok()
                .filter(|volume| *volume <= 100)
                .ok_or(UpnpError::INVALID_ARGS)?;
            renderer.set_volume(volume);
            Ok(Vec::new())
        }
        "GetMute" => {
            require_master(request)?;
            let muted = renderer.snapshot().muted;
            Ok(vec![("CurrentMute", u8::from(muted).to_string())])
        }
        "SetMute" => {
            require_master(request)?;
            renderer.set_mute(parse_bool(request.arg("DesiredMute")?)?);
            Ok(Vec::new())
        }
        _ => Err(UpnpError::INVALID_ACTION),
    }
}

/// The evented variables carried in RenderingControl's `LastChange`.
pub fn last_change_values(s: &TransportSnapshot) -> Vec<EventVar> {
    vec![
        EventVar::new("PresetNameList", FACTORY_DEFAULTS),
        EventVar::new("Volume", s.volume.to_string()).channel(MASTER),
        EventVar::new("Mute", u8::from(s.muted).to_string()).channel(MASTER),
    ]
}
