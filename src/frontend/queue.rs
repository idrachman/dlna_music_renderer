//! The OpenHome play queue, as the settings page shows it.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
};

use serde::Serialize;

use crate::{didl, renderer::ControlProtocol, upnp::OpenHomePlaylist};

#[derive(Serialize)]
pub struct QueueResponse {
    pub version: String,
    /// Omitted when the page already has this version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracks: Option<Vec<QueueTrack>>,
}

#[derive(Serialize)]
pub struct QueueTrack {
    pub id: u32,
    pub artist: Option<String>,
    pub title: Option<String>,
    pub duration_seconds: Option<u64>,
    pub current: bool,
}

/// The queue in playing order. It is blank while a DLNA controller drives
/// playback, since the OpenHome queue is not what is playing then.
///
/// `known` is the version the page already has. The version is derived from
/// what would be shown: track IDs are never reused within a run and their
/// metadata never changes, and `instance` differs between runs.
pub fn queue_response(
    playlist: &OpenHomePlaylist,
    controller: Option<ControlProtocol>,
    instance: &str,
    known: Option<&str>,
) -> QueueResponse {
    let visible = controller != Some(ControlProtocol::UpnpAv);
    playlist.with_queue(|queue| {
        let mut hasher = DefaultHasher::new();
        visible.hash(&mut hasher);
        if visible {
            queue.play_order.hash(&mut hasher);
            queue.current_id.hash(&mut hasher);
        }
        let version = format!("{instance}-{:016x}", hasher.finish());
        if known == Some(version.as_str()) {
            return QueueResponse {
                version,
                tracks: None,
            };
        }

        let by_id: HashMap<u32, _> = queue.tracks.iter().map(|t| (t.id, t)).collect();
        let order = if visible { &queue.play_order[..] } else { &[] };
        let tracks = order
            .iter()
            .filter_map(|id| by_id.get(id))
            .map(|entry| {
                let non_empty = |text: Option<String>| text.filter(|text| !text.is_empty());
                let metadata = didl::parse(&entry.metadata).unwrap_or_default();
                let duration_seconds = metadata
                    .resource_for(&entry.uri)
                    .and_then(|res| res.duration_seconds);
                QueueTrack {
                    id: entry.id,
                    artist: non_empty(metadata.artist),
                    title: non_empty(metadata.title),
                    duration_seconds,
                    current: entry.id == queue.current_id,
                }
            })
            .collect();
        QueueResponse {
            version,
            tracks: Some(tracks),
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::queue_response;
    use crate::{
        audio::PlayerHandle,
        renderer::{ControlProtocol, Renderer},
        upnp::{OpenHomePlaylist, PlaylistSnapshot, PlaylistTrack},
    };

    fn playlist(tracks: &[(u32, &str)], play_order: &[u32], current: u32) -> Arc<OpenHomePlaylist> {
        let renderer = Renderer::new(
            "test".to_owned(),
            "Test".to_owned(),
            PlayerHandle::detached(),
        );
        let playlist = OpenHomePlaylist::new(Arc::new(renderer));
        playlist.replace_state(PlaylistSnapshot {
            tracks: tracks
                .iter()
                .map(|(id, metadata)| PlaylistTrack {
                    id: *id,
                    uri: format!("http://media/{id}.flac"),
                    metadata: (*metadata).to_owned(),
                })
                .collect(),
            play_order: play_order.to_vec(),
            current_id: current,
            ..PlaylistSnapshot::default()
        });
        playlist
    }

    fn didl(artist: &str, title: &str) -> String {
        format!(
            r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/"><item id="1" parentID="0" restricted="1"><dc:title>{title}</dc:title><upnp:artist>{artist}</upnp:artist><res protocolInfo="http-get:*:audio/flac:*" duration="0:09:22.000">http://media/x.flac</res></item></DIDL-Lite>"#
        )
    }

    #[test]
    fn lists_the_queue_in_playing_order_and_marks_the_current_track() {
        let list = playlist(
            &[(1, &didl("A", "One")), (2, &didl("B", "Two"))],
            &[2, 1],
            1,
        );
        let tracks = queue_response(&list, None, "run", None).tracks.unwrap();
        assert_eq!(tracks.iter().map(|t| t.id).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(
            tracks.iter().map(|t| t.current).collect::<Vec<_>>(),
            [false, true]
        );
        assert_eq!(tracks[0].artist.as_deref(), Some("B"));
        assert_eq!(tracks[0].title.as_deref(), Some("Two"));
        assert_eq!(tracks[0].duration_seconds, Some(562));
    }

    #[test]
    fn unreadable_metadata_still_lists_the_track() {
        let list = playlist(&[(1, ""), (2, "<not xml")], &[1, 2], 0);
        let tracks = queue_response(&list, None, "run", None).tracks.unwrap();
        assert_eq!(tracks.len(), 2);
        assert!(
            tracks
                .iter()
                .all(|t| t.artist.is_none() && t.title.is_none() && t.duration_seconds.is_none())
        );
    }

    #[test]
    fn tracks_are_sent_only_when_something_changed() {
        let list = playlist(&[(1, ""), (2, "")], &[1, 2], 1);
        let first = queue_response(&list, None, "run", None);
        assert!(
            queue_response(&list, None, "run", Some(&first.version))
                .tracks
                .is_none()
        );
        // A new current track, and a restarted renderer, both count as changes.
        let moved = playlist(&[(1, ""), (2, "")], &[1, 2], 2);
        assert!(
            queue_response(&moved, None, "run", Some(&first.version))
                .tracks
                .is_some()
        );
        assert!(
            queue_response(&list, None, "rerun", Some(&first.version))
                .tracks
                .is_some()
        );
    }

    #[test]
    fn a_dlna_controller_blanks_the_list_until_openhome_returns() {
        let list = playlist(&[(1, "")], &[1], 1);
        let shown = queue_response(&list, Some(ControlProtocol::OpenHome), "run", None);
        let blank = queue_response(
            &list,
            Some(ControlProtocol::UpnpAv),
            "run",
            Some(&shown.version),
        );
        assert_eq!(blank.tracks.as_ref().map(Vec::len), Some(0));
        let back = queue_response(
            &list,
            Some(ControlProtocol::OpenHome),
            "run",
            Some(&blank.version),
        );
        assert_eq!(back.tracks.map(|t| t.len()), Some(1));
    }
}
