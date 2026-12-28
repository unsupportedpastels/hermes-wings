use std::io::{Read, Write};
// wings:loopback-only
use std::net::TcpStream;
use std::sync::{Arc, Mutex};

use super::*;

/// A file whose bytes say where they are, and the reads made of it.
struct Clip {
    len: u64,
    reads: Mutex<Vec<(u64, u64)>>,
}

impl Clip {
    fn new(len: u64) -> Arc<Self> {
        Arc::new(Self {
            len,
            reads: Mutex::default(),
        })
    }

    fn byte(at: u64) -> u8 {
        (at % 251) as u8
    }

    fn reads(&self) -> Vec<(u64, u64)> {
        lock(&self.reads).clone()
    }
}

impl MediaSource for Clip {
    fn read(&self, first: u64, len: u64) -> Result<MediaPart, u16> {
        lock(&self.reads).push((first, len));
        if first >= self.len {
            return Err(416);
        }
        let end = (first + len).min(self.len);
        Ok(MediaPart {
            total: self.len,
            bytes: (first..end).map(Self::byte).collect(),
        })
    }
}

fn start(clip: &Arc<Clip>) -> MediaServer {
    MediaServer::start(Arc::clone(clip) as Arc<dyn MediaSource>, "video/mp4").expect("start")
}

// wings:loopback-only
fn ask(server: &MediaServer, method: &str, target: &str, extra: &str) -> TcpStream {
    // wings:loopback-only
    let mut stream = TcpStream::connect(server.addr).expect("connect");
    let host = &server.shared.host;
    write!(
        stream,
        "{method} {target} HTTP/1.1\r\nHost: {host}\r\n{extra}\r\n"
    )
    .expect("send");
    stream
}

fn get(server: &MediaServer, method: &str, extra: &str) -> (String, Vec<u8>) {
    let mut raw = Vec::new();
    let mut stream = ask(server, method, &server.shared.path, extra);
    let _ = stream.read_to_end(&mut raw);
    let at = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("head");
    (
        String::from_utf8(raw[..at].to_vec()).expect("text"),
        raw[at + 4..].to_vec(),
    )
}

#[test]
fn a_range_is_answered_exactly_and_read_in_parts() {
    let clip = Clip::new(5 * 1024 * 1024);
    let server = start(&clip);
    assert!(clip.reads().is_empty(), "listening reads nothing");
    let (head, body) = get(&server, "GET", "Range: bytes=100-\r\n");
    assert!(head.starts_with("HTTP/1.1 206 "), "{head}");
    assert!(
        head.contains("Content-Range: bytes 100-5242879/5242880"),
        "{head}"
    );
    assert!(head.contains("Content-Length: 5242780"), "{head}");
    assert_eq!(body.len(), 5_242_780);
    let right = |(i, b): (usize, &u8)| *b == Clip::byte(100 + i as u64);
    assert!(body.iter().enumerate().all(right));
    let reads = clip.reads();
    assert_eq!(reads[0], (100, FIRST_PART));
    assert!(reads.iter().all(|(_, len)| *len <= NEXT_PART), "{reads:?}");

    let (head, body) = get(&server, "GET", "Range: bytes=0-1\r\n");
    assert!(head.contains("Content-Range: bytes 0-1/5242880"), "{head}");
    assert_eq!(body, [0, 1]);
    let (head, body) = get(&server, "GET", "Range: bytes=-3\r\n");
    assert!(
        head.contains("bytes 5242877-5242879/5242880") && body.len() == 3,
        "{head}"
    );
    let (head, _) = get(&server, "GET", "Range: bytes=9999999-\r\n");
    assert!(head.starts_with("HTTP/1.1 416 "), "{head}");
    assert!(head.contains("Content-Range: bytes */5242880"), "{head}");
}

#[test]
fn a_whole_file_and_its_head_are_served_without_a_range() {
    let clip = Clip::new(1000);
    let server = start(&clip);
    let (head, body) = get(&server, "GET", "");
    assert!(head.starts_with("HTTP/1.1 200 ") && body.len() == 1000);
    let (head, body) = get(&server, "HEAD", "");
    assert!(head.contains("Content-Length: 1000") && body.is_empty());
}

/// A page elsewhere cannot guess the address, and what is served can never run as a page.
#[test]
fn only_the_exact_address_is_answered_and_never_as_a_page() {
    let clip = Clip::new(10);
    let server = start(&clip);
    let status = |method: &str, target: &str| {
        let mut out = String::new();
        let _ = ask(&server, method, target, "").read_to_string(&mut out);
        out.split(' ').nth(1).map(str::to_owned).unwrap_or_default()
    };
    assert_eq!(status("GET", "/"), "404");
    assert_eq!(status("GET", &format!("{}x", server.shared.path)), "404");
    assert_eq!(status("POST", &server.shared.path), "405");
    assert!(clip.reads().is_empty(), "a refused request reads nothing");
    let mut other = String::new();
    // wings:loopback-only
    let mut stream = TcpStream::connect(server.addr).expect("connect");
    let path = &server.shared.path;
    write!(stream, "GET {path} HTTP/1.1\r\nHost: evil.test\r\n\r\n").expect("send");
    let _ = stream.read_to_string(&mut other);
    assert!(other.starts_with("HTTP/1.1 404 "), "{other}");
    let (head, _) = get(&server, "GET", "");
    assert!(head.contains("Content-Type: video/mp4") && head.contains("nosniff"));
    assert!(head.contains("default-src 'none'; sandbox"), "{head}");
}

/// A player that stops taking bytes stops the reading, and dropping the server frees everything.
#[test]
fn a_player_that_waits_costs_no_reads_and_dropping_ends_it() {
    let clip = Clip::new(2 * 1024 * 1024 * 1024);
    let server = start(&clip);
    let mut stream = ask(&server, "GET", &server.shared.path, "Range: bytes=0-\r\n");
    let mut some = [0u8; 4096];
    stream.read_exact(&mut some).expect("starts");
    let mut before = clip.reads().len();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(300));
        let now = clip.reads().len();
        if now == before {
            break;
        }
        before = now;
    }
    assert!(before < 64, "{before} parts read ahead of 2048");
    let shared = Arc::clone(&server.shared);
    drop(server);
    let mut rest = Vec::new();
    let _ = stream.read_to_end(&mut rest);
    while !lock(&shared.open).is_empty() {
        std::thread::yield_now();
    }
    assert_eq!(clip.reads().len(), before);
}
