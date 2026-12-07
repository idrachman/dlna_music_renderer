//! OpenHome Product:1 — advertises the renderer's single Playlist source.

use super::{
    description::{ActionSpec, Direction::*, StateVariable as Var},
    soap::{Request, UpnpError},
};
use crate::renderer::Renderer;

/// The optional OpenHome services this product implements beyond Product
/// and its sources. Control points read it to decide which services to use.
const ATTRIBUTES: &str = "Time";

const SOURCE_XML: &str = r#"<SourceList><Source><SystemName>Playlist</SystemName><Type>Playlist</Type><Name>Playlist</Name><Visible>1</Visible></Source></SourceList>"#;

pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        name: "Manufacturer",
        args: &[
            ("Name", Out, "ManufacturerName"),
            ("Info", Out, "ManufacturerInfo"),
            ("Url", Out, "ManufacturerUrl"),
            ("ImageUri", Out, "ManufacturerImageUri"),
        ],
    },
    ActionSpec {
        name: "Model",
        args: &[
            ("Name", Out, "ModelName"),
            ("Info", Out, "ModelInfo"),
            ("Url", Out, "ModelUrl"),
            ("ImageUri", Out, "ModelImageUri"),
        ],
    },
    ActionSpec {
        name: "Product",
        args: &[
            ("Room", Out, "ProductRoom"),
            ("Name", Out, "ProductName"),
            ("Info", Out, "ProductInfo"),
            ("Url", Out, "ProductUrl"),
            ("ImageUri", Out, "ProductImageUri"),
        ],
    },
    ActionSpec {
        name: "Standby",
        args: &[("Value", Out, "Standby")],
    },
    ActionSpec {
        name: "SetStandby",
        args: &[("Value", In, "Standby")],
    },
    ActionSpec {
        name: "SourceCount",
        args: &[("Value", Out, "SourceCount")],
    },
    ActionSpec {
        name: "SourceXml",
        args: &[("Value", Out, "SourceXml")],
    },
    ActionSpec {
        name: "SourceIndex",
        args: &[("Value", Out, "SourceIndex")],
    },
    ActionSpec {
        name: "SetSourceIndex",
        args: &[("Value", In, "SourceIndex")],
    },
    ActionSpec {
        name: "SetSourceIndexByName",
        args: &[("Value", In, "A_ARG_TYPE_SetSourceIndexByName_Value")],
    },
    ActionSpec {
        name: "SetSourceBySystemName",
        args: &[("Value", In, "A_ARG_TYPE_SetSourceBySystemName_Value")],
    },
    ActionSpec {
        name: "Source",
        args: &[
            ("Index", In, "SourceIndex"),
            ("SystemName", Out, "A_ARG_TYPE_Source_SystemName"),
            ("Type", Out, "A_ARG_TYPE_Source_Type"),
            ("Name", Out, "A_ARG_TYPE_Source_Name"),
            ("Visible", Out, "A_ARG_TYPE_Source_Visible"),
        ],
    },
    ActionSpec {
        name: "Attributes",
        args: &[("Value", Out, "Attributes")],
    },
    ActionSpec {
        name: "SourceXmlChangeCount",
        args: &[("Value", Out, "A_ARG_TYPE_SourceXmlChangeCount_Value")],
    },
];

pub const STATE_VARIABLES: &[Var] = &[
    Var::new("ManufacturerName", "string").evented(),
    Var::new("ManufacturerInfo", "string").evented(),
    Var::new("ManufacturerUrl", "string").evented(),
    Var::new("ManufacturerImageUri", "string").evented(),
    Var::new("ModelName", "string").evented(),
    Var::new("ModelInfo", "string").evented(),
    Var::new("ModelUrl", "string").evented(),
    Var::new("ModelImageUri", "string").evented(),
    Var::new("ProductRoom", "string").evented(),
    Var::new("ProductName", "string").evented(),
    Var::new("ProductInfo", "string").evented(),
    Var::new("ProductUrl", "string").evented(),
    Var::new("ProductImageUri", "string").evented(),
    Var::new("Standby", "boolean").evented(),
    Var::new("SourceIndex", "ui4").evented(),
    Var::new("SourceCount", "ui4").evented(),
    Var::new("SourceXml", "string").evented(),
    Var::new("Attributes", "string").evented(),
    Var::new("A_ARG_TYPE_SetSourceIndexByName_Value", "string"),
    Var::new("A_ARG_TYPE_SetSourceBySystemName_Value", "string"),
    Var::new("A_ARG_TYPE_Source_SystemName", "string"),
    Var::new("A_ARG_TYPE_Source_Type", "string"),
    Var::new("A_ARG_TYPE_Source_Name", "string"),
    Var::new("A_ARG_TYPE_Source_Visible", "boolean"),
    Var::new("A_ARG_TYPE_SourceXmlChangeCount_Value", "ui4"),
];

pub fn invoke(
    renderer: &Renderer,
    request: &Request,
) -> Result<Vec<(&'static str, String)>, UpnpError> {
    let name = renderer.friendly_name();
    match request.action.as_str() {
        "Manufacturer" => Ok(vec![
            ("Name", "IMD Technology Services, LLC".to_owned()),
            ("Info", "DLNA Music Renderer".to_owned()),
            ("Url", String::new()),
            ("ImageUri", String::new()),
        ]),
        "Model" => Ok(vec![
            ("Name", "DLNA Music Renderer".to_owned()),
            ("Info", "Bit-perfect network music renderer".to_owned()),
            ("Url", String::new()),
            ("ImageUri", String::new()),
        ]),
        "Product" => Ok(vec![
            ("Room", String::new()),
            ("Name", name),
            ("Info", "OpenHome Playlist source".to_owned()),
            ("Url", String::new()),
            ("ImageUri", String::new()),
        ]),
        "Standby" => Ok(vec![("Value", "0".to_owned())]),
        "SetStandby" if request.arg("Value")?.trim() == "0" => Ok(Vec::new()),
        "SetStandby" => Err(UpnpError::INVALID_ARGS),
        "SourceCount" => Ok(vec![("Value", "1".to_owned())]),
        "SourceXml" => Ok(vec![("Value", SOURCE_XML.to_owned())]),
        "SourceIndex" => Ok(vec![("Value", "0".to_owned())]),
        "SetSourceIndex" if request.arg("Value")?.trim() == "0" => Ok(Vec::new()),
        "SetSourceIndex" => Err(UpnpError::INVALID_ARGS),
        "SetSourceIndexByName" | "SetSourceBySystemName"
            if request
                .arg("Value")?
                .trim()
                .eq_ignore_ascii_case("Playlist") =>
        {
            Ok(Vec::new())
        }
        "SetSourceIndexByName" | "SetSourceBySystemName" => Err(UpnpError::INVALID_ARGS),
        "Source" if request.arg("Index")?.trim() == "0" => Ok(vec![
            ("SystemName", "Playlist".to_owned()),
            ("Type", "Playlist".to_owned()),
            ("Name", "Playlist".to_owned()),
            ("Visible", "1".to_owned()),
        ]),
        "Source" => Err(UpnpError::INVALID_ARGS),
        "Attributes" => Ok(vec![("Value", ATTRIBUTES.to_owned())]),
        "SourceXmlChangeCount" => Ok(vec![("Value", "1".to_owned())]),
        _ => Err(UpnpError::INVALID_ACTION),
    }
}

pub fn evented_properties(renderer: &Renderer) -> Vec<(&'static str, String)> {
    vec![
        (
            "ManufacturerName",
            "IMD Technology Services, LLC".to_owned(),
        ),
        ("ManufacturerInfo", "DLNA Music Renderer".to_owned()),
        ("ManufacturerUrl", String::new()),
        ("ManufacturerImageUri", String::new()),
        ("ModelName", "DLNA Music Renderer".to_owned()),
        ("ModelInfo", "Bit-perfect network music renderer".to_owned()),
        ("ModelUrl", String::new()),
        ("ModelImageUri", String::new()),
        ("ProductRoom", String::new()),
        ("ProductName", renderer.friendly_name()),
        ("ProductInfo", "OpenHome Playlist source".to_owned()),
        ("ProductUrl", String::new()),
        ("ProductImageUri", String::new()),
        ("Standby", "0".to_owned()),
        ("SourceIndex", "0".to_owned()),
        ("SourceCount", "1".to_owned()),
        ("SourceXml", SOURCE_XML.to_owned()),
        ("Attributes", ATTRIBUTES.to_owned()),
    ]
}

#[cfg(test)]
mod tests {
    use super::invoke;
    use crate::{audio::PlayerHandle, renderer::Renderer, upnp::soap::Request};

    fn request(action: &str, args: &str) -> Request {
        Request::parse(&format!(
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><u:{action} xmlns:u="urn:av-openhome-org:service:Product:1">{args}</u:{action}></s:Body></s:Envelope>"#
        ))
        .unwrap()
    }

    #[test]
    fn product_exposes_the_single_playlist_source() {
        let renderer = Renderer::new(
            "test".to_owned(),
            "Living Room".to_owned(),
            PlayerHandle::detached(),
        );
        assert_eq!(
            invoke(&renderer, &request("SourceCount", "")).unwrap(),
            vec![("Value", "1".to_owned())]
        );
        assert_eq!(
            invoke(&renderer, &request("Source", "<Index>0</Index>")).unwrap(),
            vec![
                ("SystemName", "Playlist".to_owned()),
                ("Type", "Playlist".to_owned()),
                ("Name", "Playlist".to_owned()),
                ("Visible", "1".to_owned()),
            ]
        );
        assert_eq!(
            invoke(&renderer, &request("Source", "<Index>1</Index>")).unwrap_err(),
            crate::upnp::soap::UpnpError::INVALID_ARGS
        );
    }
}
