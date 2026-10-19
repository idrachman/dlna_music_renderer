//! RenderingControl:1 — only the mandatory preset actions.
//!
//! Volume and mute are optional in the spec and deliberately not offered:
//! output is bit-perfect, so level is controlled by the DAC or amplifier.
//! Control points see no volume control rather than one that does nothing.

use super::{
    description::{ActionSpec, Direction::*, StateVariable as Var},
    eventing::EventVar,
    soap::{Request, UpnpError},
};
use crate::renderer::TransportSnapshot;

const FACTORY_DEFAULTS: &str = "FactoryDefaults";

const IID: (&str, super::description::Direction, &str) =
    ("InstanceID", In, "A_ARG_TYPE_InstanceID");

pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        name: "ListPresets",
        args: &[IID, ("CurrentPresetNameList", Out, "PresetNameList")],
    },
    ActionSpec {
        name: "SelectPreset",
        args: &[IID, ("PresetName", In, "A_ARG_TYPE_PresetName")],
    },
];

pub const STATE_VARIABLES: &[Var] = &[
    Var::new("PresetNameList", "string"),
    Var::new("LastChange", "string").evented(),
    Var::new("A_ARG_TYPE_InstanceID", "ui4"),
    Var::new("A_ARG_TYPE_PresetName", "string").allowed(&[FACTORY_DEFAULTS]),
];

pub fn invoke(request: &Request) -> Result<Vec<(&'static str, String)>, UpnpError> {
    request.require_instance_zero()?;

    match request.action.as_str() {
        "ListPresets" => Ok(vec![("CurrentPresetNameList", FACTORY_DEFAULTS.to_owned())]),
        // There are no adjustable settings, so the factory preset is always in effect.
        "SelectPreset" if request.arg("PresetName")?.trim() == FACTORY_DEFAULTS => Ok(Vec::new()),
        "SelectPreset" => Err(UpnpError::INVALID_PRESET_NAME),
        _ => Err(UpnpError::INVALID_ACTION),
    }
}

/// The evented variables carried in RenderingControl's `LastChange`.
pub fn last_change_values(_snapshot: &TransportSnapshot) -> Vec<EventVar> {
    vec![EventVar::new("PresetNameList", FACTORY_DEFAULTS)]
}
