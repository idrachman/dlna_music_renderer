//! SSDP discovery: announces the renderer on the LAN and answers M-SEARCH.

use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::{net::UdpSocket, sync::watch, time::sleep};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::{
    net::{self, SSDP_MULTICAST, SSDP_PORT},
    upnp::{self, DESCRIPTION_PATH, DEVICE_TYPE, Service},
};

/// How long control points may cache an announcement.
const MAX_AGE_SECS: u64 = 1800;
/// Re-announce well within `MAX_AGE_SECS` so caches never expire.
const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(300);
/// UPnP 1.1 recommends a TTL of 2 for SSDP multicast.
const MULTICAST_TTL: u32 = 2;
/// Responses are spread over at most this many seconds, whatever MX says.
const MAX_RESPONSE_DELAY_SECS: u64 = 5;
/// Gap between byebye and alive after a rename, so control points drop
/// their cached description before seeing the device again.
const REANNOUNCE_GAP: Duration = Duration::from_millis(500);

pub struct SsdpConfig {
    pub uuid: String,
    pub http_port: u16,
    /// Overrides automatic address detection when set.
    pub advertise_ip: Option<Ipv4Addr>,
}

#[derive(Clone, Copy)]
enum Announcement {
    Alive,
    ByeBye,
}

/// One thing the renderer can be discovered as, with its unique service name.
#[derive(Debug, PartialEq, Eq)]
struct Target {
    nt: String,
    usn: String,
}

struct Responder {
    config: SsdpConfig,
    /// Interface used for multicast and for announcements' LOCATION.
    interface: Ipv4Addr,
    socket: UdpSocket,
    server: String,
}

/// Runs discovery until `shutdown` fires, then says goodbye.
///
/// Renaming the renderer (via `names`) triggers a byebye/alive pair so
/// control points re-read the description and pick up the new name.
pub async fn run(
    config: SsdpConfig,
    mut names: watch::Receiver<String>,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let interface = config.advertise_ip.unwrap_or_else(net::primary_ipv4);
    let socket = bind_multicast(interface)?;
    let responder = Arc::new(Responder {
        config,
        interface,
        socket,
        server: upnp::server_header(),
    });
    info!(%interface, "SSDP discovery active");

    let mut announce = tokio::time::interval(ANNOUNCE_INTERVAL);
    let mut buffer = vec![0u8; 4096];

    loop {
        tokio::select! {
            _ = announce.tick() => responder.announce(Announcement::Alive).await,
            received = responder.socket.recv_from(&mut buffer) => match received {
                Ok((length, source)) => {
                    if let Some(search) = parse_search(&buffer[..length]) {
                        Arc::clone(&responder).answer(search, source);
                    }
                }
                // Windows reports ICMP "port unreachable" from an earlier send
                // as an error on the next receive; it is harmless.
                Err(error) => debug!(%error, "SSDP receive error"),
            },
            changed = names.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                let name = names.borrow_and_update().clone();
                info!(%name, "renderer renamed, re-announcing");
                responder.announce(Announcement::ByeBye).await;
                sleep(REANNOUNCE_GAP).await;
                responder.announce(Announcement::Alive).await;
            }
            _ = shutdown.changed() => {
                responder.announce(Announcement::ByeBye).await;
                info!("SSDP byebye sent");
                return Ok(());
            }
        }
    }
}

fn bind_multicast(interface: Ipv4Addr) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // Windows' own SSDP Discovery service usually already holds port 1900.
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, SSDP_PORT)).into())?;

    let join_on = if interface.is_loopback() {
        Ipv4Addr::UNSPECIFIED
    } else {
        interface
    };
    socket.join_multicast_v4(&SSDP_MULTICAST, &join_on)?;
    if !interface.is_loopback() {
        socket.set_multicast_if_v4(&interface)?;
    }
    socket.set_multicast_ttl_v4(MULTICAST_TTL)?;
    socket.set_multicast_loop_v4(true)?;
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket.into())
}

impl Responder {
    fn targets(&self) -> Vec<Target> {
        let udn = format!("uuid:{}", self.config.uuid);
        let mut targets = vec![
            Target {
                nt: "upnp:rootdevice".to_owned(),
                usn: format!("{udn}::upnp:rootdevice"),
            },
            Target {
                nt: udn.clone(),
                usn: udn.clone(),
            },
            Target {
                nt: DEVICE_TYPE.to_owned(),
                usn: format!("{udn}::{DEVICE_TYPE}"),
            },
        ];
        targets.extend(Service::ALL.iter().map(|service| Target {
            nt: service.urn().to_owned(),
            usn: format!("{udn}::{}", service.urn()),
        }));
        targets
    }

    fn location(&self, ip: Ipv4Addr) -> String {
        format!("http://{ip}:{}{DESCRIPTION_PATH}", self.config.http_port)
    }

    async fn announce(&self, kind: Announcement) {
        let destination = SocketAddr::from((SSDP_MULTICAST, SSDP_PORT));
        let location = self.location(self.interface);
        for target in self.targets() {
            let message = match kind {
                Announcement::Alive => format!(
                    "NOTIFY * HTTP/1.1\r\nHOST: {SSDP_MULTICAST}:{SSDP_PORT}\r\nCACHE-CONTROL: max-age={MAX_AGE_SECS}\r\nLOCATION: {location}\r\nNT: {nt}\r\nNTS: ssdp:alive\r\nSERVER: {server}\r\nUSN: {usn}\r\n\r\n",
                    nt = target.nt,
                    usn = target.usn,
                    server = self.server,
                ),
                Announcement::ByeBye => format!(
                    "NOTIFY * HTTP/1.1\r\nHOST: {SSDP_MULTICAST}:{SSDP_PORT}\r\nNT: {nt}\r\nNTS: ssdp:byebye\r\nUSN: {usn}\r\n\r\n",
                    nt = target.nt,
                    usn = target.usn,
                ),
            };
            if let Err(error) = self.socket.send_to(message.as_bytes(), destination).await {
                warn!(%error, "failed to send SSDP announcement");
            }
        }
    }

    /// Replies to an M-SEARCH after the random delay the spec asks for, so
    /// many devices answering at once do not flood the searcher.
    fn answer(self: Arc<Self>, search: Search, source: SocketAddr) {
        let targets: Vec<Target> = self
            .targets()
            .into_iter()
            .filter(|target| search.target == "ssdp:all" || search.target == target.nt)
            .collect();
        if targets.is_empty() {
            return;
        }

        let ip = match (self.config.advertise_ip, source.ip()) {
            (Some(ip), _) => ip,
            (None, peer @ IpAddr::V4(_)) => net::local_ipv4_for(peer, self.interface),
            (None, IpAddr::V6(_)) => self.interface,
        };
        let location = self.location(ip);
        let max_delay_ms = search.max_wait_secs.min(MAX_RESPONSE_DELAY_SECS) * 1000;
        let delay = Duration::from_millis(random_below(max_delay_ms + 1));

        tokio::spawn(async move {
            sleep(delay).await;
            for target in targets {
                // For ssdp:all each response names the concrete target.
                let st = if search.target == "ssdp:all" {
                    &target.nt
                } else {
                    &search.target
                };
                let message = format!(
                    "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age={MAX_AGE_SECS}\r\nEXT:\r\nLOCATION: {location}\r\nSERVER: {server}\r\nST: {st}\r\nUSN: {usn}\r\nContent-Length: 0\r\n\r\n",
                    server = self.server,
                    usn = target.usn,
                );
                if let Err(error) = self.socket.send_to(message.as_bytes(), source).await {
                    debug!(%error, %source, "failed to answer M-SEARCH");
                }
            }
        });
    }
}

/// A discovery request we should answer.
#[derive(Debug, PartialEq, Eq)]
struct Search {
    target: String,
    max_wait_secs: u64,
}

/// Parses an M-SEARCH datagram; anything else (including other devices'
/// NOTIFY traffic) yields `None`.
fn parse_search(datagram: &[u8]) -> Option<Search> {
    let text = std::str::from_utf8(datagram).ok()?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next()?;
    if !request_line.starts_with("M-SEARCH * ") {
        return None;
    }

    let headers: HashMap<String, &str> = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_uppercase(), value.trim()))
        .collect();

    if headers.get("MAN").map(|man| man.trim_matches('"')) != Some("ssdp:discover") {
        return None;
    }
    let target = headers.get("ST")?.to_string();
    // Unicast searches may omit MX and expect an immediate reply.
    let max_wait_secs = headers
        .get("MX")
        .and_then(|mx| mx.parse().ok())
        .unwrap_or(0);
    Some(Search {
        target,
        max_wait_secs,
    })
}

/// Cheap randomness for response jitter, without pulling in a RNG crate.
fn random_below(bound: u64) -> u64 {
    (Uuid::new_v4().as_u128() % u128::from(bound.max(1))) as u64
}

#[cfg(test)]
mod tests {
    use super::{Search, parse_search};

    #[test]
    fn parses_m_search() {
        let request = b"M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 3\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\n\r\n";
        assert_eq!(
            parse_search(request),
            Some(Search {
                target: "urn:schemas-upnp-org:device:MediaRenderer:1".to_owned(),
                max_wait_secs: 3,
            })
        );
    }

    #[test]
    fn ignores_notify_and_malformed_searches() {
        assert_eq!(
            parse_search(b"NOTIFY * HTTP/1.1\r\nNT: upnp:rootdevice\r\n\r\n"),
            None
        );
        assert_eq!(
            parse_search(b"M-SEARCH * HTTP/1.1\r\nST: ssdp:all\r\n\r\n"),
            None
        );
    }
}
