# Play Queue Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Show the OpenHome play queue beneath the current track on the settings page.

**Architecture:** A new `GET /api/queue` reads the OpenHome playlist and returns the tracks only when a content-derived version differs from the one the page sends. The page calls it on its existing 2-second poll.

**Tech Stack:** Rust, axum, serde; plain HTML, CSS and JavaScript (no new dependencies).

**Spec:** [docs/superpowers/specs/2026-12-14-play-queue-design.md](../specs/2026-12-14-play-queue-design.md)

## Global Constraints

- Columns are exactly **Artist**, **Track Title**, **Duration**. No format information for queued tracks.
- The note reads exactly `Only available in OH mode` and is always shown.
- The list is blank when the last controller is UPnP AV; it is shown when the controller is OpenHome or none yet.
- Order is `play_order`; the current track is marked `▶`.
- Missing values read `Unknown artist`, `Unknown title`, `—`.
- Do not commit unless the user asks.

## Review Focus

- Titles or artists containing markup (`<img onerror=…>`) from a media server: shown as plain text (Task 2, Step 3).
- Empty or malformed metadata: the track is still listed, with the placeholders (Task 1 test).
- DLNA takes over, then OpenHome plays again: the list blanks, then returns (Task 1 test).
- Renderer restarts while the page stays open: the page never keeps the old queue (Task 1 test).
- A long queue or very long titles: the list scrolls and wraps, and the page itself never jumps (Task 2, Step 4).

---

### Task 1: Queue API

**Files:**
- Create: `src/frontend/queue.rs`
- Modify: `src/frontend/mod.rs` (`FrontendState`, `router`, tests), `src/upnp/openhome_playlist.rs`, `src/upnp/mod.rs:24`, `src/main.rs:70`

**Interfaces:**
- Consumes: `OpenHomePlaylist`, `Renderer::controller()`, `didl::parse`, `TrackMetadata::resource_for`.
- Produces:
  - `OpenHomePlaylist::with_queue<R>(&self, read: impl FnOnce(&PlaylistSnapshot) -> R) -> R` (reads under the lock, no clone of the queue).
  - `#[cfg(test)] OpenHomePlaylist::replace_state(&self, state: PlaylistSnapshot)`, and `#[cfg(test)] pub use openhome_playlist::{PlaylistSnapshot, PlaylistTrack};` in `upnp/mod.rs`.
  - `frontend::router(renderer, playlist: Arc<OpenHomePlaylist>, config, config_path, exit_tx)`; `FrontendState` gains `playlist` and `instance: Arc<str>` (a new UUID v4 per launch).
  - `queue::queue_response(playlist: &OpenHomePlaylist, controller: Option<ControlProtocol>, instance: &str, known: Option<&str>) -> QueueResponse`
  - JSON: `{"version": String, "tracks": [{"id": u32, "artist": String|null, "title": String|null, "duration_seconds": u64|null, "current": bool}]}`; `tracks` is omitted when `known` equals `version`.

- [ ] **Step 1: Write the failing tests** in `src/frontend/queue.rs`

Helpers: `playlist(tracks: &[(u32, &str)], play_order: &[u32], current: u32) -> Arc<OpenHomePlaylist>` (id, metadata; URI `http://media/{id}.flac`) built with `replace_state`; `didl(artist, title)` returning a DIDL-Lite item with `<res duration="0:09:22.000">`.

```rust
#[test]
fn lists_the_queue_in_playing_order_and_marks_the_current_track() {
    let list = playlist(&[(1, &didl("A", "One")), (2, &didl("B", "Two"))], &[2, 1], 1);
    let tracks = queue_response(&list, None, "run", None).tracks.unwrap();
    assert_eq!(tracks.iter().map(|t| t.id).collect::<Vec<_>>(), [2, 1]);
    assert_eq!(tracks.iter().map(|t| t.current).collect::<Vec<_>>(), [false, true]);
    assert_eq!(tracks[0].artist.as_deref(), Some("B"));
    assert_eq!(tracks[0].title.as_deref(), Some("Two"));
    assert_eq!(tracks[0].duration_seconds, Some(562));
}

#[test]
fn unreadable_metadata_still_lists_the_track() {
    let list = playlist(&[(1, ""), (2, "<not xml")], &[1, 2], 0);
    let tracks = queue_response(&list, None, "run", None).tracks.unwrap();
    assert_eq!(tracks.len(), 2);
    assert!(tracks.iter().all(|t| t.artist.is_none() && t.title.is_none() && t.duration_seconds.is_none()));
}

#[test]
fn tracks_are_sent_only_when_something_changed() {
    let list = playlist(&[(1, ""), (2, "")], &[1, 2], 1);
    let first = queue_response(&list, None, "run", None);
    assert!(queue_response(&list, None, "run", Some(&first.version)).tracks.is_none());
    // A new current track, and a restarted renderer, both count as changes.
    let moved = playlist(&[(1, ""), (2, "")], &[1, 2], 2);
    assert!(queue_response(&moved, None, "run", Some(&first.version)).tracks.is_some());
    assert!(queue_response(&list, None, "rerun", Some(&first.version)).tracks.is_some());
}

#[test]
fn a_dlna_controller_blanks_the_list_until_openhome_returns() {
    let list = playlist(&[(1, "")], &[1], 1);
    let shown = queue_response(&list, Some(ControlProtocol::OpenHome), "run", None);
    let blank = queue_response(&list, Some(ControlProtocol::UpnpAv), "run", Some(&shown.version));
    assert_eq!(blank.tracks.as_ref().map(Vec::len), Some(0));
    let back = queue_response(&list, Some(ControlProtocol::OpenHome), "run", Some(&blank.version));
    assert_eq!(back.tracks.map(|t| t.len()), Some(1));
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test --no-default-features frontend`
Expected: compile errors for the missing `queue_response` and `replace_state`.

- [ ] **Step 3: Implement**

`version` is `"{instance}-{hash:016x}"`, hashing with `DefaultHasher` what the page would show: whether the list is visible, then (if visible) `play_order` and `current_id`. Track ids are never reused within a run and their metadata never changes, so this covers every change without relying on `changed()` being called. Build the tracks only when the version differs, looking ids up through a `HashMap`. Empty artist or title becomes `None`, as in `now_playing_response`.

Add the handler for `GET /api/queue?version=<v>` (`version` optional) and its route, pass `Arc::clone(&openhome_playlist)` in `main.rs`, and give the existing `FrontendState` in the `mod.rs` test the two new fields.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test --no-default-features`
Expected: all tests PASS, no new warnings.

### Task 2: Queue list on the page

**Files:**
- Modify: `src/frontend/index.html:144` (inside the Now playing section, after the error line), `src/frontend/app.js`, `src/frontend/styles.css`, `README.md:14`

**Interfaces:**
- Consumes: the `GET /api/queue` JSON from Task 1; `formatDuration` in `app.js`.

- [ ] **Step 1: Add the markup**

A `<p class="queue-note">Only available in OH mode</p>`, then `<div id="queue-scroll" class="queue-scroll" tabindex="0" aria-label="Play queue">` holding a `<table>` with headers `Artist`, `Track Title`, `Duration` (preceded by an unlabelled marker column) and `<tbody id="queue-rows">`.

- [ ] **Step 2: Style it** to match the `.now-playing` panel

Fixed height `260px`, `overflow-y: auto`, sticky header row, `overflow-wrap: anywhere` in cells, tabular numerals for durations, the current row bold in `var(--green)`. It must fit the `max-width: 680px` layout without horizontal scrolling.

- [ ] **Step 3: Add `refreshQueue()` to `app.js`**

Runs on load, on the 2-second interval and on `visibilitychange`; returns early when `document.hidden` or a request is still in flight. Keeps the last `version` and leaves the table untouched when the reply has no `tracks`. Cells are filled with `textContent` only, never `innerHTML`. The current row's marker cell is `▶`. When the current track id differs from the previous one, set `#queue-scroll`'s `scrollTop` to show that row below the sticky header (not `scrollIntoView`, which also scrolls the page).

- [ ] **Step 4: Check it by eye**

Run: `cargo run --no-default-features`, open <http://localhost:49494> (stop any installed copy first, as it holds the port).
With an OpenHome control app, queue more tracks than fit, then check: order and arrow are right; skipping moves the arrow and scrolls the list but not the page; scrolling by hand is not undone by the next poll; shuffle reorders; clearing the queue empties the list; playing from a DLNA app blanks it; a narrow window still fits.
If no control app is available, report this step as not done.

- [ ] **Step 5: Update the README** "Browser-based settings page" bullet to mention the play queue (OpenHome mode only).
