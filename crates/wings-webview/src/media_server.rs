//! A loopback address that hands one media file to the player's web view, a part at a time.
//!
//! The player asks for byte ranges. Each range is read from [`MediaSource`] in parts and passed on
//! as the player takes it, so a long clip never sits in memory and a paused one costs nothing. The
//! address is random, holds no file name, session or sign-in, and dies with the [`MediaServer`].

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener};
// wings:loopback-only
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::embed::http::{ParsedRequest, parse_request_head, reason_phrase, validate_host};
use crate::policy::{constant_time_eq, mint_capability_token};

/// The first part of a range is small, so that playback starts soon.
pub const FIRST_PART: u64 = 256 * 1024;
/// Every later part.
pub const NEXT_PART: u64 = 1024 * 1024;

const MAX_HEAD: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 6;
const HEAD_TIMEOUT: Duration = Duration::from_secs(2);
const WAKE_TIMEOUT: Duration = Duration::from_millis(200);

/// Part of a file, and how long the whole file is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaPart {
    pub total: u64,
    pub bytes: Vec<u8>,
}

/// Where the file comes from.
pub trait MediaSource: Send + Sync {
    /// Reads at most `len` bytes from `first`. An error is the HTTP status that says why.
    fn read(&self, first: u64, len: u64) -> Result<MediaPart, u16>;
}

struct Shared {
    source: Arc<dyn MediaSource>,
    mime: &'static str,
    host: String,
    path: String,
    stop: AtomicBool,
    /// Length of the file plus one, or 0 while it is not known.
    total: AtomicU64,
    // wings:loopback-only
    open: Mutex<Vec<(u64, TcpStream)>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Serves one file until dropped.
pub struct MediaServer {
    shared: Arc<Shared>,
    addr: SocketAddr,
    accept: Option<JoinHandle<()>>,
}

impl MediaServer {
    /// Starts listening. Nothing is read from `source` until the player asks.
    pub fn start(source: Arc<dyn MediaSource>, mime: &'static str) -> std::io::Result<Self> {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            source,
            mime,
            host: format!("127.0.0.1:{}", addr.port()),
            path: format!("/{}", mint_capability_token()),
            stop: AtomicBool::new(false),
            total: AtomicU64::new(0),
            open: Mutex::default(),
        });
        let for_loop = Arc::clone(&shared);
        let accept = std::thread::Builder::new()
            .name("wings-media-serve".to_owned())
            .spawn(move || accept_loop(&listener, &for_loop))?;
        Ok(Self {
            shared,
            addr,
            accept: Some(accept),
        })
    }

    /// The address to play.
    pub fn url(&self) -> String {
        format!("http://{}{}", self.shared.host, self.shared.path)
    }
}

impl Drop for MediaServer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        for (_, stream) in lock(&self.shared.open).drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
        // Wakes the blocking `accept()`.
        // wings:loopback-only
        let _ = TcpStream::connect_timeout(&self.addr, WAKE_TIMEOUT);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>) {
    let mut next = 0u64;
    while let Ok((stream, _)) = listener.accept() {
        if shared.stop.load(Ordering::Acquire) {
            return;
        }
        let Ok(kept) = stream.try_clone() else {
            continue;
        };
        next += 1;
        let id = next;
        {
            let mut open = lock(&shared.open);
            if open.len() >= MAX_CONNECTIONS {
                continue;
            }
            open.push((id, kept));
        }
        let for_worker = Arc::clone(shared);
        let worker = std::thread::Builder::new()
            .name("wings-media-part".to_owned())
            .spawn(move || {
                let mut stream = stream;
                let _ = answer(&mut stream, &for_worker);
                let _ = stream.shutdown(Shutdown::Both);
                lock(&for_worker.open).retain(|(open, _)| *open != id);
            });
        if worker.is_err() {
            lock(&shared.open).retain(|(open, _)| *open != id);
        }
        // Dropped while this connection was being added.
        if shared.stop.load(Ordering::Acquire) {
            for (_, stream) in lock(&shared.open).drain(..) {
                let _ = stream.shutdown(Shutdown::Both);
            }
            return;
        }
    }
}

// wings:loopback-only
fn read_head(stream: &mut TcpStream) -> Option<ParsedRequest> {
    stream.set_read_timeout(Some(HEAD_TIMEOUT)).ok()?;
    let (mut head, mut chunk) = (Vec::with_capacity(1024), [0u8; 1024]);
    loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        head.extend_from_slice(&chunk[..n]);
        if let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            head.truncate(end + 2);
            return parse_request_head(&head);
        }
        if head.len() > MAX_HEAD {
            return None;
        }
    }
}

/// What the player asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wanted {
    Whole,
    From(u64, Option<u64>),
    Last(u64),
}

fn wanted(request: &ParsedRequest) -> Wanted {
    let header = request.headers.iter().find(|(k, _)| k == "range");
    let parse = |raw: &str| {
        let (unit, spec) = raw.trim().split_once('=')?;
        let (first, last) = spec.trim().split_once('-')?;
        if !unit.eq_ignore_ascii_case("bytes") {
            return None;
        }
        match (first.trim(), last.trim()) {
            ("", last) => last.parse().ok().map(Wanted::Last),
            (first, "") => first.parse().ok().map(|f| Wanted::From(f, None)),
            (first, last) => {
                let (first, last) = (first.parse().ok()?, last.parse().ok()?);
                (first <= last).then_some(Wanted::From(first, Some(last)))
            }
        }
    };
    header
        .and_then(|(_, raw)| parse(raw))
        .unwrap_or(Wanted::Whole)
}

impl Shared {
    fn read(&self, first: u64, len: u64) -> Result<MediaPart, u16> {
        let part = self.source.read(first, len)?;
        let had = self
            .total
            .swap(part.total.saturating_add(1), Ordering::AcqRel);
        // The file changed under the player: what follows no longer fits what it has.
        if had != 0 && had != part.total.saturating_add(1) {
            return Err(502);
        }
        if part.bytes.len() as u64 > len || (part.bytes.is_empty() && first < part.total) {
            return Err(502);
        }
        Ok(part)
    }
}

fn head(status: u16, shared: &Shared, extra: &str) -> String {
    format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {}\r\n{extra}Accept-Ranges: bytes\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: cross-origin\r\n\
         Content-Security-Policy: default-src 'none'; sandbox\r\nConnection: close\r\n\r\n",
        reason_phrase(status),
        shared.mime,
    )
}

// wings:loopback-only
fn refuse(stream: &mut TcpStream, shared: &Shared, status: u16) -> std::io::Result<()> {
    let extra = match (status, shared.total.load(Ordering::Acquire)) {
        (416, known @ 1..) => format!(
            "Content-Length: 0\r\nContent-Range: bytes */{}\r\n",
            known - 1
        ),
        _ => "Content-Length: 0\r\n".to_owned(),
    };
    stream.write_all(head(status, shared, &extra).as_bytes())
}

// wings:loopback-only
fn answer(stream: &mut TcpStream, shared: &Shared) -> std::io::Result<()> {
    let Some(request) = read_head(stream) else {
        return Ok(());
    };
    let known = constant_time_eq(request.target.as_bytes(), shared.path.as_bytes());
    if !validate_host(&request.headers, &shared.host) || !known {
        return refuse(stream, shared, 404);
    }
    let is_head = request.method == "HEAD";
    if !is_head && request.method != "GET" {
        return refuse(stream, shared, 405);
    }
    let asked = wanted(&request);
    let (first, last) = match asked {
        Wanted::Whole => (0, None),
        Wanted::From(first, last) => (first, last),
        // The end of the file is only known once the file is.
        Wanted::Last(count) => match shared.read(0, 1) {
            Ok(part) if count > 0 && part.total > 0 => (part.total.saturating_sub(count), None),
            Ok(_) => return refuse(stream, shared, 416),
            Err(status) => return refuse(stream, shared, status),
        },
    };
    let room = |at: u64| last.map_or(u64::MAX, |last| (last - at).saturating_add(1));
    let mut part = match shared.read(first, FIRST_PART.min(room(first))) {
        Ok(part) => part,
        Err(status) => return refuse(stream, shared, status),
    };
    let total = part.total;
    if first >= total && !(total == 0 && asked == Wanted::Whole) {
        return refuse(stream, shared, 416);
    }
    let end = last.map_or(total, |last| last.saturating_add(1).min(total));
    let length = format!("Content-Length: {}\r\n", end.saturating_sub(first));
    let reply = match asked {
        Wanted::Whole => head(200, shared, &length),
        _ => {
            let range = format!(
                "{length}Content-Range: bytes {first}-{}/{total}\r\n",
                end - 1
            );
            head(206, shared, &range)
        }
    };
    stream.write_all(reply.as_bytes())?;
    if is_head {
        return Ok(());
    }
    let mut at = first;
    loop {
        // Waits here while the player has enough, so nothing more is read for a paused clip.
        stream.write_all(&part.bytes)?;
        at += part.bytes.len() as u64;
        if at >= end || shared.stop.load(Ordering::Acquire) {
            return stream.flush();
        }
        // The headers are out: a failure can only end the connection, and the player asks again.
        let Ok(next) = shared.read(at, NEXT_PART.min(end - at)) else {
            return Ok(());
        };
        part = next;
    }
}

#[cfg(test)]
#[path = "media_server_tests.rs"]
mod tests;
