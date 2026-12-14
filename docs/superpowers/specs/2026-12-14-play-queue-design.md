# Play queue on the settings page

## Intent

Show the renderer's queued tracks beneath the current track in **Now playing**.

## Behaviour

- A vertically scrollable, fixed-height list with the columns **Artist**,
  **Track Title** and **Duration**.
- The note **"Only available in OH mode"** is always shown above the list.
- The list is filled from the OpenHome Playlist queue. It is blank when the
  queue is empty, or when a DLNA / UPnP AV controller last drove playback, even
  if an older OpenHome queue is still held. A queue pushed before anything has
  played is shown.
- The whole queue is listed in playing order (so shuffle is reflected), with
  an arrow (▶) on the current track. Played tracks stay in the list until the
  controller removes them.
- Missing artist and title read "Unknown artist" and "Unknown title", as for
  the current track. A missing duration reads `—`.
- When the current track changes, the list scrolls to keep it in view. It does
  not otherwise move the user's scroll position.

## Non-goals

- Controlling or editing the queue from the page.
- Showing the DLNA "next track".
- Any format information for queued tracks. The current track above the list
  keeps its Format field.

## Approaches

| Approach | Trade-off |
|---|---|
| **Fetch separately, send the list only when it changes (chosen)** | A little more code; stays light with 1,000 tracks |
| Send the queue with every Now Playing check | Simplest, but resends the whole queue every 2 seconds |
| Server push (server-sent events) | Instant, but a new kind of connection for no needed benefit |

Up to 2 seconds of delay is acceptable.

## Design

- New `GET /api/queue?version=<v>`. The page calls it on the existing 2-second
  poll, passing the version it last received.
- If nothing changed, the reply is just the version. Otherwise it is the version
  plus the tracks, each with artist, title, duration and a `current`
  flag.
- The version must change when the queue, its order or the current track
  changes, when the list is blanked or restored by a change of controller, and
  after a renderer restart.
- `main.rs` passes the `OpenHomePlaylist` to the frontend router.

## Tests

Rust tests for: playing order with shuffle, the current flag, a blank list under
DLNA control, and an unchanged version returning no tracks. The page layout is checked by eye.

## Left to the builder

Styling, matching the existing Now playing panel, and the exact JSON field names.
