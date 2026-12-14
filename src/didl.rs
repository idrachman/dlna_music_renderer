//! DIDL-Lite track metadata and the audio formats this renderer accepts.

use quick_xml::{Reader, events::Event};

use crate::xml;

/// MIME types advertised in `SinkProtocolInfo` and accepted by `SetAVTransportURI`.
pub const SUPPORTED_MIME_TYPES: &[&str] = &[
    "audio/aiff",
    "audio/dff",
    "audio/dsd",
    "audio/dsf",
    "audio/flac",
    "audio/mp3",
    "audio/mpeg",
    "audio/mp4",
    "audio/ogg",
    "audio/vorbis",
    "audio/wav",
    "audio/wave",
    "audio/vnd.wave",
    "audio/x-aiff",
    "audio/x-dff",
    "audio/x-dsd",
    "audio/x-dsf",
    "audio/x-flac",
    "audio/x-m4a",
    "audio/x-wav",
    "application/ogg",
    "video/mp4",
];

const SUPPORTED_EXTENSIONS: &[&str] = &[
    "aif", "aiff", "aifc", "dff", "dsf", "flac", "m4a", "m4b", "m4p", "m4v", "mp3", "mp4", "oga",
    "ogg", "wav", "wave",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrackMetadata {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub resources: Vec<Resource>,
}

/// One `<res>` element: a URI the item can be fetched from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resource {
    pub uri: String,
    pub protocol_info: Option<String>,
    pub duration_seconds: Option<u64>,
}

impl Resource {
    /// The MIME type from the third field of `protocolInfo`, e.g.
    /// `http-get:*:audio/flac:*` -> `audio/flac`.
    pub fn mime_type(&self) -> Option<&str> {
        self.protocol_info.as_deref()?.split(':').nth(2)
    }
}

impl TrackMetadata {
    /// The `<res>` matching `uri`, or the first one if none match exactly.
    pub fn resource_for(&self, uri: &str) -> Option<&Resource> {
        self.resources
            .iter()
            .find(|res| res.uri == uri)
            .or_else(|| self.resources.first())
    }

    /// The length the metadata gives for `uri`.
    pub fn duration_of(&self, uri: &str) -> Option<u64> {
        self.resource_for(uri)?.duration_seconds
    }
}

/// How confident we are that a URI points at something we can play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatCheck {
    Supported,
    Unsupported,
    /// Neither the metadata nor the URI says what the stream is. Many media
    /// servers use extension-less URLs, so these are accepted and left to the
    /// decoder to judge.
    Unknown,
}

pub fn check_format(uri: &str, metadata: Option<&TrackMetadata>) -> FormatCheck {
    if let Some(mime) = metadata
        .and_then(|meta| meta.resource_for(uri))
        .and_then(Resource::mime_type)
        .filter(|mime| *mime != "*")
    {
        let mime = mime.split(';').next().unwrap_or(mime).trim();
        return if SUPPORTED_MIME_TYPES
            .iter()
            .any(|m| m.eq_ignore_ascii_case(mime))
        {
            FormatCheck::Supported
        } else {
            FormatCheck::Unsupported
        };
    }

    let path = uri.split(['?', '#']).next().unwrap_or(uri);
    let file_name = path.rsplit('/').next().unwrap_or(path);
    match file_name.rsplit_once('.') {
        Some((_, ext))
            if SUPPORTED_EXTENSIONS
                .iter()
                .any(|e| e.eq_ignore_ascii_case(ext)) =>
        {
            FormatCheck::Supported
        }
        Some((_, ext))
            if ext.len() <= 4
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic()) =>
        {
            FormatCheck::Unsupported
        }
        _ => FormatCheck::Unknown,
    }
}

/// Whether the metadata or the URI says this is a DSD file (DSF or DSDIFF).
pub fn is_dsd(uri: &str, metadata: Option<&TrackMetadata>) -> bool {
    let dsd_mime = metadata
        .and_then(|meta| meta.resource_for(uri))
        .and_then(Resource::mime_type)
        .map(|mime| {
            mime.split(';')
                .next()
                .unwrap_or(mime)
                .trim()
                .to_ascii_lowercase()
        })
        .is_some_and(|mime| {
            matches!(
                mime.strip_prefix("audio/")
                    .map(|kind| kind.trim_start_matches("x-")),
                Some("dsf" | "dff" | "dsd")
            )
        });
    let path = uri
        .split(['?', '#'])
        .next()
        .unwrap_or(uri)
        .to_ascii_lowercase();
    dsd_mime || path.ends_with(".dsf") || path.ends_with(".dff")
}

/// Parses the first `<item>` of a DIDL-Lite document.
///
/// Returns `None` for empty or malformed metadata; control points send all
/// sorts of things here, and playback should not depend on it.
pub fn parse(didl: &str) -> Option<TrackMetadata> {
    if didl.trim().is_empty() {
        return None;
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Field {
        Title,
        Artist,
        Creator,
        Res,
    }

    let mut reader = Reader::from_str(didl);
    let mut meta = TrackMetadata::default();
    let mut creator = None;
    let mut in_item = false;
    let mut field: Option<Field> = None;
    let mut text = String::new();
    let mut pending_res = Resource::default();

    loop {
        match reader.read_event().ok()? {
            Event::Start(start) => {
                let local = start.local_name();
                match local.as_ref() {
                    "item" if !in_item => in_item = true,
                    _ if !in_item => {}
                    "title" => field = Some(Field::Title),
                    "artist" => field = Some(Field::Artist),
                    "creator" => field = Some(Field::Creator),
                    "res" => {
                        field = Some(Field::Res);
                        pending_res = Resource::default();
                        for attribute in start.attributes().flatten() {
                            let value = xml::attribute_value(&attribute);
                            match attribute.key.local_name().as_ref() {
                                "protocolInfo" => pending_res.protocol_info = value,
                                "duration" => {
                                    pending_res.duration_seconds =
                                        value.as_deref().and_then(parse_hms)
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => field = None,
                }
                text.clear();
            }
            Event::Text(t) if field.is_some() => xml::push_text(&mut text, &t),
            Event::GeneralRef(r) if field.is_some() => xml::push_reference(&mut text, &r),
            Event::CData(c) if field.is_some() => {
                text.push_str(&c.xml_content(quick_xml::XmlVersion::Implicit1_0))
            }
            Event::End(end) => {
                let value = text.trim().to_owned();
                let present = !value.is_empty();
                match field.take() {
                    Some(Field::Title) if present && meta.title.is_none() => {
                        meta.title = Some(value);
                    }
                    // Prefer upnp:artist; keep the first one (often role-less).
                    Some(Field::Artist) if present && meta.artist.is_none() => {
                        meta.artist = Some(value);
                    }
                    Some(Field::Creator) if present && creator.is_none() => creator = Some(value),
                    Some(Field::Res) => {
                        pending_res.uri = value;
                        meta.resources.push(std::mem::take(&mut pending_res));
                    }
                    _ => {}
                }
                text.clear();
                if in_item && end.local_name().as_ref() == "item" {
                    break;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    if meta.artist.is_none() {
        meta.artist = creator;
    }
    in_item.then_some(meta)
}

/// Parses `H+:MM:SS[.F+]` (also tolerating `MM:SS` and plain seconds) into
/// whole seconds.
pub fn parse_hms(text: &str) -> Option<u64> {
    let text = text.trim().trim_start_matches('+');
    let whole = text.split('.').next()?;
    let mut seconds = 0u64;
    for part in whole.split(':') {
        let value: u64 = part.parse().ok()?;
        seconds = seconds.checked_mul(60)?.checked_add(value)?;
    }
    Some(seconds)
}

/// Formats seconds as `H:MM:SS`, the UPnP time format.
pub fn format_hms(seconds: u64) -> String {
    format!(
        "{}:{:02}:{:02}",
        seconds / 3600,
        (seconds / 60) % 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/">
<item id="42" parentID="7" restricted="1">
<dc:title>Tom &amp; Jerry&#39;s Theme</dc:title>
<dc:creator>Composer</dc:creator>
<upnp:artist role="Performer">Band</upnp:artist>
<upnp:album>Cartoons</upnp:album>
<upnp:albumArtURI>http://server/art.jpg</upnp:albumArtURI>
<upnp:class>object.item.audioItem.musicTrack</upnp:class>
<res protocolInfo="http-get:*:audio/x-flac:*" duration="0:03:25.500">http://server/track.flac?id=1&amp;q=2</res>
</item>
</DIDL-Lite>"#;

    #[test]
    fn empty_artist_and_title_count_as_missing() {
        let meta = parse(
            "<DIDL-Lite><item><title></title><artist>  </artist><creator>Someone</creator></item></DIDL-Lite>",
        )
        .unwrap();
        assert_eq!(meta.title, None);
        assert_eq!(meta.artist.as_deref(), Some("Someone"));
    }

    #[test]
    fn parses_music_track() {
        let meta = parse(SAMPLE).unwrap();
        assert_eq!(meta.title.as_deref(), Some("Tom & Jerry's Theme"));
        assert_eq!(meta.artist.as_deref(), Some("Band"));
        let res = &meta.resources[0];
        assert_eq!(res.uri, "http://server/track.flac?id=1&q=2");
        assert_eq!(res.mime_type(), Some("audio/x-flac"));
        assert_eq!(res.duration_seconds, Some(205));
    }

    #[test]
    fn empty_or_broken_metadata_is_ignored() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("not xml <<<"), None);
    }

    #[test]
    fn format_check_accepts_supported_mime_types_and_extensions() {
        let meta = parse(SAMPLE).unwrap();
        assert_eq!(
            check_format("http://server/x", Some(&meta)),
            FormatCheck::Supported
        );
        assert_eq!(
            check_format("http://s/a.AIFF", None),
            FormatCheck::Supported
        );
        assert_eq!(
            check_format("http://s/a.mp3?x=1", None),
            FormatCheck::Supported
        );
        assert_eq!(check_format("http://s/a.mp4", None), FormatCheck::Supported);
        assert_eq!(check_format("http://s/a.m4a", None), FormatCheck::Supported);
        assert_eq!(check_format("http://s/a.oga", None), FormatCheck::Supported);
        assert_eq!(check_format("http://s/a.wav", None), FormatCheck::Supported);
        assert_eq!(
            check_format("http://s/a.aac", None),
            FormatCheck::Unsupported
        );
        assert_eq!(
            check_format("http://s/a.opus", None),
            FormatCheck::Unsupported
        );
        assert_eq!(
            check_format("http://s/a.caf", None),
            FormatCheck::Unsupported
        );
        assert_eq!(
            check_format("http://s/stream/1234", None),
            FormatCheck::Unknown
        );

        let mp3 = TrackMetadata {
            resources: vec![Resource {
                uri: "http://s/a".into(),
                protocol_info: Some("http-get:*:audio/mpeg:*".into()),
                duration_seconds: None,
            }],
            ..Default::default()
        };
        assert_eq!(
            check_format("http://s/a", Some(&mp3)),
            FormatCheck::Supported
        );
    }

    #[test]
    fn time_round_trip() {
        assert_eq!(parse_hms("1:02:03"), Some(3723));
        assert_eq!(parse_hms("02:03.25"), Some(123));
        assert_eq!(format_hms(3723), "1:02:03");
        assert_eq!(parse_hms("abc"), None);
    }
}
