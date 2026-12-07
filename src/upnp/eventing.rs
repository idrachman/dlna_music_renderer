//! GENA eventing: SUBSCRIBE / UNSUBSCRIBE handling and NOTIFY delivery.
//!
//! Control points subscribe to a service's event URL with a callback URL.
//! Whenever the renderer's state changes, the changed variables are sent to
//! every subscriber of the affected service as an HTTP `NOTIFY` request.

use std::{
    collections::HashMap,
    fmt::Write as _,
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::mpsc,
    time::{sleep, timeout},
};
use tracing::{debug, info};
use uuid::Uuid;

use super::{
    AppState, OpenHomePlaylist, Service, av_transport, connection_manager, openhome_product,
    openhome_time, rendering_control,
};
use crate::{
    renderer::{Renderer, TransportSnapshot},
    xml,
};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(1800);
const MIN_TIMEOUT: Duration = Duration::from_secs(60);
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(5);
/// UPnP limits LastChange events to 5 per second; changes arriving faster
/// than this are coalesced.
const MODERATION_INTERVAL: Duration = Duration::from_millis(200);
const EXPIRY_SWEEP_INTERVAL: Duration = Duration::from_secs(60);
/// The initial event must arrive after the SUBSCRIBE response, which the
/// handler cannot observe being sent; this short pause makes that ordering
/// reliable in practice.
const INITIAL_EVENT_DELAY: Duration = Duration::from_millis(100);
/// Events queued per subscriber before new ones are dropped (unresponsive
/// subscriber).
const QUEUE_DEPTH: usize = 32;

/// A state variable inside a `LastChange` event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventVar {
    pub name: &'static str,
    pub value: String,
}

impl EventVar {
    pub fn new(name: &'static str, value: impl Into<String>) -> Self {
        Self {
            name,
            value: value.into(),
        }
    }
}

struct Subscription {
    service: Service,
    expires: Instant,
    queue: mpsc::Sender<String>,
}

pub struct EventHub {
    renderer: Arc<Renderer>,
    openhome_playlist: Arc<OpenHomePlaylist>,
    subscriptions: Mutex<HashMap<String, Subscription>>,
}

impl EventHub {
    pub fn new(renderer: Arc<Renderer>, openhome_playlist: Arc<OpenHomePlaylist>) -> Arc<Self> {
        Arc::new(Self {
            renderer,
            openhome_playlist,
            subscriptions: Mutex::new(HashMap::new()),
        })
    }

    fn subscriptions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Subscription>> {
        self.subscriptions
            .lock()
            .expect("subscription table poisoned")
    }

    fn subscribe(&self, service: Service, callbacks: Vec<Callback>, lifetime: Duration) -> String {
        let sid = format!("uuid:{}", Uuid::new_v4());
        let (queue, pending) = mpsc::channel(QUEUE_DEPTH);
        // Every new subscriber first receives the full current state (SEQ 0).
        let _ = queue.try_send(self.initial_event(service));
        info!(%sid, ?service, callback = %callbacks[0].url, "event subscription added");
        tokio::spawn(deliver(sid.clone(), callbacks, pending));

        self.subscriptions().insert(
            sid.clone(),
            Subscription {
                service,
                expires: Instant::now() + lifetime,
                queue,
            },
        );
        sid
    }

    fn renew(&self, service: Service, sid: &str, lifetime: Duration) -> bool {
        match self.subscriptions().get_mut(sid) {
            Some(sub) if sub.service == service && sub.expires > Instant::now() => {
                sub.expires = Instant::now() + lifetime;
                true
            }
            _ => false,
        }
    }

    fn unsubscribe(&self, service: Service, sid: &str) -> bool {
        let mut subscriptions = self.subscriptions();
        if subscriptions
            .get(sid)
            .is_some_and(|sub| sub.service == service)
        {
            subscriptions.remove(sid);
            info!(%sid, "event subscription removed");
            true
        } else {
            false
        }
    }

    fn remove_expired(subscriptions: &mut HashMap<String, Subscription>) {
        let now = Instant::now();
        subscriptions.retain(|sid, sub| {
            let keep = sub.expires > now && !sub.queue.is_closed();
            if !keep {
                debug!(%sid, "event subscription expired");
            }
            keep
        });
    }

    fn publish(&self, service: Service, body: &str) {
        let mut subscriptions = self.subscriptions();
        Self::remove_expired(&mut subscriptions);
        for (sid, sub) in subscriptions
            .iter()
            .filter(|(_, sub)| sub.service == service)
        {
            if sub.queue.try_send(body.to_owned()).is_err() {
                debug!(%sid, "subscriber is not keeping up, event dropped");
            }
        }
    }

    fn initial_event(&self, service: Service) -> String {
        if service == Service::OpenHomeTime {
            return property_set(&openhome_time::evented_properties(
                &self.renderer.snapshot(),
            ));
        }
        if service == Service::OpenHomeProduct {
            return property_set(&openhome_product::evented_properties(&self.renderer));
        }
        if service == Service::OpenHomePlaylist {
            return property_set(
                &self
                    .openhome_playlist
                    .snapshot()
                    .evented_properties(&self.renderer.snapshot()),
            );
        }
        match evented_values(service, &self.renderer.snapshot()) {
            Some(values) => last_change_event(service, &values),
            None => property_set(&connection_manager::evented_properties()),
        }
    }

    /// Watches the renderer and publishes `LastChange` events until the
    /// renderer is dropped.
    pub async fn run(self: Arc<Self>) {
        let mut changes = self.renderer.subscribe();
        let mut previous = changes.borrow_and_update().clone();
        let mut playlist_changes = self.openhome_playlist.subscribe();
        let mut previous_playlist = self.openhome_playlist.snapshot();
        let mut names = self.renderer.subscribe_friendly_name();
        let mut sweep = tokio::time::interval(EXPIRY_SWEEP_INTERVAL);

        loop {
            tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let current = changes.borrow_and_update().clone();
                    if let Err(error) =
                        self.openhome_playlist.observe_transport(&previous, &current)
                    {
                        tracing::warn!(
                            code = error.code,
                            description = error.description,
                            "could not queue the next OpenHome playlist track"
                        );
                    }
                    for service in [Service::AvTransport, Service::RenderingControl] {
                        let (Some(before), Some(after)) = (
                            evented_values(service, &previous),
                            evented_values(service, &current),
                        ) else {
                            continue;
                        };
                        let changed: Vec<EventVar> = before
                            .into_iter()
                            .zip(after)
                            .filter_map(|(old, new)| (old != new).then_some(new))
                            .collect();
                        if !changed.is_empty() {
                            self.publish(service, &last_change_event(service, &changed));
                        }
                    }
                    let changed = changed_properties(
                        &openhome_time::evented_properties(&previous),
                        &openhome_time::evented_properties(&current),
                    );
                    if !changed.is_empty() {
                        self.publish(Service::OpenHomeTime, &property_set(&changed));
                    }
                    let before_openhome =
                        previous_playlist.evented_properties(&previous);
                    let after_openhome = previous_playlist.evented_properties(&current);
                    let changed = changed_properties(&before_openhome, &after_openhome);
                    if !changed.is_empty() {
                        self.publish(
                            Service::OpenHomePlaylist,
                            &property_set(&changed),
                        );
                    }
                    previous = current;
                    sleep(MODERATION_INTERVAL).await;
                }
                changed = playlist_changes.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let current_playlist = self.openhome_playlist.snapshot();
                    let transport = self.renderer.snapshot();
                    let before = previous_playlist.evented_properties(&transport);
                    let after = current_playlist.evented_properties(&transport);
                    let changed = changed_properties(&before, &after);
                    if !changed.is_empty() {
                        self.publish(Service::OpenHomePlaylist, &property_set(&changed));
                    }
                    previous_playlist = current_playlist;
                }
                changed = names.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let name = names.borrow_and_update().clone();
                    self.publish(
                        Service::OpenHomeProduct,
                        &property_set(&[("ProductName", name)]),
                    );
                }
                _ = sweep.tick() => Self::remove_expired(&mut self.subscriptions()),
            }
        }
    }
}

/// The variables a service reports through `LastChange`, or `None` for
/// services that event their variables directly.
fn evented_values(service: Service, snapshot: &TransportSnapshot) -> Option<Vec<EventVar>> {
    match service {
        Service::AvTransport => Some(av_transport::last_change_values(snapshot)),
        Service::RenderingControl => Some(rendering_control::last_change_values(snapshot)),
        Service::ConnectionManager
        | Service::OpenHomePlaylist
        | Service::OpenHomeProduct
        | Service::OpenHomeTime => None,
    }
}

fn changed_properties(
    before: &[(&'static str, String)],
    after: &[(&'static str, String)],
) -> Vec<(&'static str, String)> {
    let mut changed = Vec::new();
    for ((before_name, before_value), (after_name, after_value)) in before.iter().zip(after) {
        if before_name == after_name && before_value != after_value {
            changed.push((*after_name, after_value.clone()));
        }
    }
    changed
}

fn property_set(properties: &[(&str, String)]) -> String {
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?><e:propertyset xmlns:e="urn:schemas-upnp-org:event-1-0">"#,
    );
    for (name, value) in properties {
        let _ = write!(
            body,
            "<e:property><{name}>{}</{name}></e:property>",
            xml::escape(value)
        );
    }
    body.push_str("</e:propertyset>");
    body
}

/// Wraps changed variables in a `LastChange` document. The document is
/// itself escaped again when placed in the property set.
fn last_change_event(service: Service, vars: &[EventVar]) -> String {
    let namespace = match service {
        Service::RenderingControl => "urn:schemas-upnp-org:metadata-1-0/RCS/",
        _ => "urn:schemas-upnp-org:metadata-1-0/AVT/",
    };
    let mut event = format!(r#"<Event xmlns="{namespace}"><InstanceID val="0">"#);
    for var in vars {
        let _ = write!(
            event,
            r#"<{} val="{}"/>"#,
            var.name,
            xml::escape(&var.value)
        );
    }
    event.push_str("</InstanceID></Event>");
    property_set(&[("LastChange", event)])
}

/// A subscriber's callback URL, split for a hand-written HTTP request.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Callback {
    url: String,
    host: String,
    port: u16,
    authority: String,
    path: String,
}

/// Parses a `CALLBACK` header: one or more `<http://...>` URLs.
fn parse_callbacks(header: &str) -> Vec<Callback> {
    header
        .split('<')
        .filter_map(|part| part.split_once('>').map(|(url, _)| url.trim()))
        .filter_map(|url| {
            let rest = url
                .get(..7)
                .filter(|scheme| scheme.eq_ignore_ascii_case("http://"))
                .map(|_| &url[7..])?;
            let (authority, path) = match rest.find('/') {
                Some(index) => (&rest[..index], &rest[index..]),
                None => (rest, "/"),
            };
            let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
                // IPv6 literal: [addr] or [addr]:port
                let (host, after) = bracketed.split_once(']')?;
                match after.strip_prefix(':') {
                    Some(port) => (host, port.parse().ok()?),
                    None => (host, 80),
                }
            } else {
                match authority.rsplit_once(':') {
                    Some((host, port)) => (host, port.parse().ok()?),
                    None => (authority, 80),
                }
            };
            (!host.is_empty()).then(|| Callback {
                url: url.to_owned(),
                host: host.to_owned(),
                port,
                authority: authority.to_owned(),
                path: path.to_owned(),
            })
        })
        .collect()
}

/// Parses `TIMEOUT: Second-N` (or `Second-infinite`), clamped to sane limits.
fn parse_timeout(value: Option<&str>) -> Duration {
    value
        .and_then(|value| {
            let (prefix, seconds) = value.trim().split_at_checked(7)?;
            prefix.eq_ignore_ascii_case("Second-").then_some(seconds)
        })
        .and_then(|seconds| seconds.parse::<u64>().ok())
        .map(|seconds| Duration::from_secs(seconds).clamp(MIN_TIMEOUT, DEFAULT_TIMEOUT))
        .unwrap_or(DEFAULT_TIMEOUT)
}

/// Sends queued events for one subscription in order, numbering them with SEQ.
async fn deliver(sid: String, callbacks: Vec<Callback>, mut pending: mpsc::Receiver<String>) {
    sleep(INITIAL_EVENT_DELAY).await;
    let mut seq: u32 = 0;
    while let Some(body) = pending.recv().await {
        let mut delivered = false;
        for callback in &callbacks {
            match send_notify(callback, &sid, seq, &body).await {
                Ok(()) => {
                    delivered = true;
                    break;
                }
                Err(error) => debug!(%sid, url = %callback.url, %error, "NOTIFY failed"),
            }
        }
        if !delivered {
            debug!(%sid, seq, "event could not be delivered to any callback");
        }
        // SEQ wraps to 1, never back to 0, which is reserved for the initial event.
        seq = seq.checked_add(1).unwrap_or(1);
    }
}

async fn send_notify(callback: &Callback, sid: &str, seq: u32, body: &str) -> io::Result<()> {
    let timed_out = |_| io::Error::new(io::ErrorKind::TimedOut, "NOTIFY timed out");
    let request = format!(
        "NOTIFY {path} HTTP/1.1\r\nHOST: {authority}\r\nCONTENT-TYPE: text/xml; charset=\"utf-8\"\r\nNT: upnp:event\r\nNTS: upnp:propchange\r\nSID: {sid}\r\nSEQ: {seq}\r\nCONTENT-LENGTH: {length}\r\nCONNECTION: close\r\n\r\n{body}",
        path = callback.path,
        authority = callback.authority,
        length = body.len(),
    );

    let exchange = async {
        let mut stream = TcpStream::connect((callback.host.as_str(), callback.port)).await?;
        stream.write_all(request.as_bytes()).await?;

        let mut response = Vec::with_capacity(128);
        let mut chunk = [0u8; 128];
        while !response.windows(2).any(|w| w == b"\r\n") && response.len() < 1024 {
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            response.extend_from_slice(&chunk[..read]);
        }
        let status_line = String::from_utf8_lossy(&response);
        let status = status_line.split_whitespace().nth(1).unwrap_or_default();
        if status == "200" {
            Ok(())
        } else {
            Err(io::Error::other(format!("subscriber answered {status:?}")))
        }
    };
    timeout(NOTIFY_TIMEOUT, exchange).await.map_err(timed_out)?
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn subscription_response(sid: &str, lifetime: Duration) -> Response {
    let mut response = StatusCode::OK.into_response();
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(sid) {
        headers.insert("SID", value);
    }
    if let Ok(value) = HeaderValue::from_str(&format!("Second-{}", lifetime.as_secs())) {
        headers.insert("TIMEOUT", value);
    }
    if let Ok(value) = HeaderValue::from_str(&super::server_header()) {
        headers.insert(header::SERVER, value);
    }
    response
}

pub fn handle(
    service: Service,
    state: &AppState,
    method: &Method,
    headers: &HeaderMap,
) -> Response {
    let sid = header_str(headers, "SID");
    let callback = header_str(headers, "CALLBACK");
    let nt = header_str(headers, "NT");
    let events = &state.events;

    match method.as_str() {
        "SUBSCRIBE" => {
            let lifetime = parse_timeout(header_str(headers, "TIMEOUT"));
            if let Some(sid) = sid {
                // Renewal must not carry the new-subscription headers.
                if callback.is_some() || nt.is_some() {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                return if events.renew(service, sid, lifetime) {
                    subscription_response(sid, lifetime)
                } else {
                    StatusCode::PRECONDITION_FAILED.into_response()
                };
            }

            if nt != Some("upnp:event") {
                return StatusCode::PRECONDITION_FAILED.into_response();
            }
            let callbacks = parse_callbacks(callback.unwrap_or_default());
            if callbacks.is_empty() {
                return StatusCode::PRECONDITION_FAILED.into_response();
            }
            let sid = events.subscribe(service, callbacks, lifetime);
            subscription_response(&sid, lifetime)
        }
        "UNSUBSCRIBE" => {
            let Some(sid) = sid else {
                return StatusCode::PRECONDITION_FAILED.into_response();
            };
            if callback.is_some() || nt.is_some() {
                return StatusCode::BAD_REQUEST.into_response();
            }
            if events.unsubscribe(service, sid) {
                StatusCode::OK.into_response()
            } else {
                StatusCode::PRECONDITION_FAILED.into_response()
            }
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_callback_header() {
        let callbacks =
            parse_callbacks("<http://192.168.1.20:49152/evt/1?x=y> <HTTP://host/> <https://no/>");
        assert_eq!(callbacks.len(), 2);
        assert_eq!(callbacks[0].host, "192.168.1.20");
        assert_eq!(callbacks[0].port, 49152);
        assert_eq!(callbacks[0].authority, "192.168.1.20:49152");
        assert_eq!(callbacks[0].path, "/evt/1?x=y");
        assert_eq!(callbacks[1].host, "host");
        assert_eq!(callbacks[1].port, 80);
        assert_eq!(callbacks[1].path, "/");
        assert!(parse_callbacks("garbage").is_empty());
    }

    #[test]
    fn parses_timeout_header() {
        assert_eq!(parse_timeout(Some("Second-300")), Duration::from_secs(300));
        assert_eq!(parse_timeout(Some("second-5")), MIN_TIMEOUT);
        assert_eq!(parse_timeout(Some("Second-99999")), DEFAULT_TIMEOUT);
        assert_eq!(parse_timeout(Some("Second-infinite")), DEFAULT_TIMEOUT);
        assert_eq!(parse_timeout(None), DEFAULT_TIMEOUT);
    }

    #[test]
    fn last_change_is_double_escaped() {
        let body = last_change_event(
            Service::RenderingControl,
            &[EventVar::new("PresetNameList", "FactoryDefaults")],
        );
        assert!(body.contains(
            "<LastChange>&lt;Event xmlns=&quot;urn:schemas-upnp-org:metadata-1-0/RCS/&quot;&gt;"
        ));
        assert!(body.contains("&lt;PresetNameList val=&quot;FactoryDefaults&quot;/&gt;"));

        let av = last_change_event(
            Service::AvTransport,
            &[EventVar::new(
                "AVTransportURIMetaData",
                "<DIDL-Lite>&amp;</DIDL-Lite>",
            )],
        );
        // `<` becomes `&lt;` in the attribute, then `&amp;lt;` in the property set.
        assert!(av.contains("val=&quot;&amp;lt;DIDL-Lite&amp;gt;&amp;amp;amp;"));
    }
}
