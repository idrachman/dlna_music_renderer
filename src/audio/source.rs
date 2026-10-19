//! An HTTP media stream with background read-ahead and byte-range seeking.
//!
//! A download thread keeps up to [`READ_AHEAD_BYTES`] buffered ahead of the
//! decoder, so brief network stalls never reach the audio device. Seeking
//! inside the buffered window is instant; seeking elsewhere starts a new
//! download with a `Range` request (the old download thread notices it is
//! stale and exits).

use std::{
    collections::VecDeque,
    io::{self, Read, Seek, SeekFrom},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread,
    time::Duration,
};

use anyhow::{Context, bail};
use symphonia::core::io::MediaSource;
use tracing::debug;

const READ_AHEAD_BYTES: usize = 8 * 1024 * 1024;
const CHUNK_BYTES: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a read may wait for data before the stream is declared stalled.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);

struct Buffer {
    /// Bumped whenever a new download replaces the current one.
    generation: u64,
    /// Absolute stream offset of `data[0]`; always the reader's position.
    start: u64,
    data: VecDeque<u8>,
    /// The current download reached the end of the file.
    complete: bool,
    error: Option<String>,
    closed: bool,
}

struct Shared {
    buffer: Mutex<Buffer>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Buffer> {
        self.buffer.lock().expect("stream buffer poisoned")
    }
}

pub struct HttpSource {
    url: String,
    agent: ureq::Agent,
    shared: Arc<Shared>,
    length: Option<u64>,
    seekable: bool,
}

impl HttpSource {
    /// Connects to `url` and starts buffering from the beginning.
    pub fn open(url: &str) -> anyhow::Result<Self> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(RESPONSE_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .into();

        let response = agent
            .get(url)
            .header("Range", "bytes=0-")
            .call()
            .with_context(|| format!("requesting {url}"))?;
        let status = response.status().as_u16();
        if status != 200 && status != 206 {
            bail!("media server answered HTTP {status} for {url}");
        }

        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let accepts_ranges = header("accept-ranges").is_some_and(|v| v.contains("bytes"));
        let seekable = status == 206 || accepts_ranges;
        let length = header("content-range")
            .and_then(|range| range.rsplit('/').next()?.parse().ok())
            .or_else(|| header("content-length").and_then(|len| len.parse().ok()));
        debug!(%url, ?length, seekable, "media stream opened");

        let shared = Arc::new(Shared {
            buffer: Mutex::new(Buffer {
                generation: 0,
                start: 0,
                data: VecDeque::new(),
                complete: false,
                error: None,
                closed: false,
            }),
            changed: Condvar::new(),
        });
        let body = response.into_body().into_reader();
        spawn_download(Arc::clone(&shared), 0, Box::new(body));

        Ok(Self {
            url: url.to_owned(),
            agent,
            shared,
            length,
            seekable,
        })
    }

    /// Discards the buffer and downloads from `offset` instead.
    fn restart_at(&self, buffer: &mut Buffer, offset: u64) {
        buffer.generation += 1;
        buffer.start = offset;
        buffer.data.clear();
        buffer.complete = false;
        buffer.error = None;

        let generation = buffer.generation;
        let shared = Arc::clone(&self.shared);
        let agent = self.agent.clone();
        let url = self.url.clone();
        thread::spawn(move || {
            let request = agent
                .get(&url)
                .header("Range", format!("bytes={offset}-"))
                .call();
            match request {
                Ok(response) if response.status().as_u16() == 206 => {
                    let body = Box::new(response.into_body().into_reader());
                    download(&shared, generation, body);
                }
                Ok(response) => fail(
                    &shared,
                    generation,
                    format!(
                        "server answered HTTP {} to a range request",
                        response.status()
                    ),
                ),
                Err(error) => fail(&shared, generation, error.to_string()),
            }
        });
        self.shared.changed.notify_all();
    }
}

fn spawn_download(shared: Arc<Shared>, generation: u64, body: Box<dyn Read + Send>) {
    thread::spawn(move || download(&shared, generation, body));
}

fn fail(shared: &Shared, generation: u64, message: String) {
    let mut buffer = shared.lock();
    if buffer.generation == generation {
        buffer.error = Some(message);
        shared.changed.notify_all();
    }
}

/// Copies the response body into the shared buffer, staying at most
/// `READ_AHEAD_BYTES` ahead of the reader. Exits when superseded.
fn download(shared: &Shared, generation: u64, mut body: Box<dyn Read + Send>) {
    let mut chunk = vec![0u8; CHUNK_BYTES];
    loop {
        {
            let mut buffer = shared.lock();
            while buffer.data.len() >= READ_AHEAD_BYTES
                && buffer.generation == generation
                && !buffer.closed
            {
                buffer = shared.changed.wait(buffer).expect("stream buffer poisoned");
            }
            if buffer.generation != generation || buffer.closed {
                return;
            }
        }

        let read = body.read(&mut chunk);

        let mut buffer = shared.lock();
        if buffer.generation != generation || buffer.closed {
            return;
        }
        match read {
            Ok(0) => {
                buffer.complete = true;
                shared.changed.notify_all();
                return;
            }
            Ok(n) => buffer.data.extend(&chunk[..n]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                buffer.error = Some(error.to_string());
                shared.changed.notify_all();
                return;
            }
        }
        shared.changed.notify_all();
    }
}

impl Read for HttpSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut buffer = self.shared.lock();
        loop {
            if !buffer.data.is_empty() {
                let n = out.len().min(buffer.data.len());
                for (slot, byte) in out.iter_mut().zip(buffer.data.drain(..n)) {
                    *slot = byte;
                }
                buffer.start += n as u64;
                self.shared.changed.notify_all();
                return Ok(n);
            }
            if let Some(error) = &buffer.error {
                return Err(io::Error::other(error.clone()));
            }
            if buffer.complete {
                return Ok(0);
            }
            let (guard, wait) = self
                .shared
                .changed
                .wait_timeout(buffer, STALL_TIMEOUT)
                .expect("stream buffer poisoned");
            buffer = guard;
            if wait.timed_out() && buffer.data.is_empty() && !buffer.complete {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "media server stopped sending data",
                ));
            }
        }
    }
}

impl Seek for HttpSource {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let mut buffer = self.shared.lock();
        let target = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => buffer.start.checked_add_signed(delta),
            SeekFrom::End(delta) => self.length.and_then(|len| len.checked_add_signed(delta)),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek position"))?;

        let buffered_end = buffer.start + buffer.data.len() as u64;
        if (buffer.start..=buffered_end).contains(&target) {
            let skip = (target - buffer.start) as usize;
            buffer.data.drain(..skip);
            buffer.start = target;
            self.shared.changed.notify_all();
        } else if self.seekable {
            self.restart_at(&mut buffer, target);
        } else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "media server does not support seeking",
            ));
        }
        Ok(target)
    }
}

impl MediaSource for HttpSource {
    fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.length
    }
}

impl Drop for HttpSource {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Seek, SeekFrom, Write},
        net::TcpListener,
        thread,
    };

    use super::HttpSource;

    /// A tiny HTTP server that honours `Range: bytes=N-` for one body.
    fn serve(body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let body = body.clone();
                thread::spawn(move || {
                    let mut request = Vec::new();
                    let mut byte = [0u8; 1];
                    while !request.ends_with(b"\r\n\r\n") {
                        if stream.read(&mut byte).unwrap_or(0) == 0 {
                            return;
                        }
                        request.push(byte[0]);
                    }
                    let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
                    let start: usize = request
                        .lines()
                        .find_map(|line| line.strip_prefix("range: bytes="))
                        .and_then(|range| range.trim_end_matches('-').parse().ok())
                        .unwrap_or(0);
                    let part = &body[start..];
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len() - 1,
                        body.len(),
                        part.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(part);
                });
            }
        });
        format!("http://{address}/track.flac")
    }

    #[test]
    fn reads_and_seeks_over_http() {
        let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let url = serve(body.clone());
        let mut source = HttpSource::open(&url).unwrap();
        assert_eq!(
            symphonia::core::io::MediaSource::byte_len(&source),
            Some(300_000)
        );

        let mut head = [0u8; 1000];
        source.read_exact(&mut head).unwrap();
        assert_eq!(&head[..], &body[..1000]);

        // Backwards: outside the buffered window, so a new range request.
        source.seek(SeekFrom::Start(10)).unwrap();
        let mut part = [0u8; 100];
        source.read_exact(&mut part).unwrap();
        assert_eq!(&part[..], &body[10..110]);

        // Forwards to near the end, then read to EOF.
        source.seek(SeekFrom::Start(299_900)).unwrap();
        let mut tail = Vec::new();
        source.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, &body[299_900..]);
    }
}
