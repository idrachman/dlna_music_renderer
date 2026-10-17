//! Small helpers shared by the SOAP, DIDL-Lite and eventing code.

use std::borrow::Cow;

use quick_xml::{
    XmlVersion,
    escape::resolve_predefined_entity,
    events::{BytesRef, BytesText, attributes::Attribute},
};

/// Escapes text for use in XML element content or attribute values.
pub fn escape(text: &str) -> Cow<'_, str> {
    quick_xml::escape::escape(text)
}

/// Appends a text event's content to `out`.
pub fn push_text(out: &mut String, text: &BytesText<'_>) {
    out.push_str(&text.xml_content(XmlVersion::Implicit1_0));
}

/// Appends the character an entity or character reference stands for.
///
/// quick-xml reports `&amp;`, `&#38;` and friends as separate events, so text
/// content has to be reassembled from text and reference events. Unknown
/// entities are kept verbatim rather than rejected, because control points
/// are not always careful about escaping.
pub fn push_reference(out: &mut String, reference: &BytesRef<'_>) {
    if let Ok(Some(ch)) = reference.resolve_char_ref() {
        out.push(ch);
        return;
    }
    let name: &str = reference;
    match resolve_predefined_entity(name) {
        Some(replacement) => out.push_str(replacement),
        None => {
            out.push('&');
            out.push_str(name);
            out.push(';');
        }
    }
}

/// An attribute's value with references resolved, or `None` if malformed.
pub fn attribute_value(attribute: &Attribute<'_>) -> Option<String> {
    attribute
        .normalized_value(XmlVersion::Implicit1_0)
        .ok()
        .map(Cow::into_owned)
}
