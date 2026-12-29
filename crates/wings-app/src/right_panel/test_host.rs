//! Scripted stand-in for the gateway's shells, spoken over a real socket handshake.
//!
//! It echoes what it is sent. `exit`, `drop`, `ask`, and `print:` lines act out what a shell or
//! a broken connection would do.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Mutex;

use serde_json::json;

use super::test_gateway::Seen;

const PROMPT: &str = "\r\n$ ";

#[derive(Default)]
struct Book {
    tickets: Vec<String>,
    next: usize,
    /// Everything each running shell has printed.
    shells: HashMap<String, Vec<u8>>,
    typed: Vec<u8>,
    sizes: Vec<(usize, usize)>,
    ended: Vec<String>,
    /// How long a new shell takes to say who it is.
    delay: std::time::Duration,
}

#[derive(Default)]
pub(crate) struct Host(Mutex<Book>);

impl Host {
    fn book(&self) -> std::sync::MutexGuard<'_, Book> {
        self.0.lock().expect("lock")
    }
    pub(crate) fn ticket(&self) -> String {
        let mut book = self.book();
        book.next += 1;
        let ticket = format!("ticket{:0>37}", book.next);
        book.tickets.push(ticket.clone());
        ticket
    }
    /// Everything typed into any shell so far.
    pub(crate) fn typed(&self) -> Vec<u8> {
        self.book().typed.clone()
    }
    /// Makes new shells slow to answer.
    pub(crate) fn start_slowly(&self, delay: std::time::Duration) {
        self.book().delay = delay;
    }
    pub(crate) fn sizes(&self) -> Vec<(usize, usize)> {
        self.book().sizes.clone()
    }
    pub(crate) fn running(&self) -> usize {
        self.book().shells.len()
    }
    pub(crate) fn ended(&self) -> usize {
        self.book().ended.len()
    }
}

pub(crate) fn header<'a>(head: &'a str, name: &str) -> &'a str {
    let mut lines = head.lines().filter_map(|l| l.split_once(':'));
    let found = lines.rfind(|(k, _)| k.eq_ignore_ascii_case(name));
    found.map_or("", |(_, v)| v.trim())
}

/// Serves one socket until it closes.
pub(crate) fn serve(stream: &mut (impl Read + Write), req: &Seen, host: &Host) {
    let offered = header(&req.head, "sec-websocket-protocol");
    let ticket = offered
        .split(", ")
        .find_map(|p| p.strip_prefix("hermes-gateway-ticket."));
    let known = {
        let mut book = host.book();
        let at = book.tickets.iter().position(|t| Some(t.as_str()) == ticket);
        at.map(|i| book.tickets.remove(i)).is_some()
    };
    if !known {
        let _ =
            stream.write_all(b"HTTP/1.1 403 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    let accept = accept_key(header(&req.head, "sec-websocket-key"));
    let reply = format!(
        "HTTP/1.1 101 X\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: \
         {accept}\r\nSec-WebSocket-Protocol: hermes-gateway-v1\r\n\r\n"
    );
    let _ = stream.write_all(reply.as_bytes());
    let arg = |k: &str| req.query.get(k).cloned().unwrap_or_default();
    let meta = |stream: &mut _, value: serde_json::Value| {
        send(
            stream,
            1,
            format!("\0HERMES_TERMINAL_META:{value}").as_bytes(),
        );
    };
    let attach = arg("attach");
    if arg("action") == "close" {
        let mut book = host.book();
        book.shells.remove(&attach);
        book.ended.push(attach.clone());
        drop(book);
        meta(stream, json!({ "terminalId": attach, "closed": true }));
        return close(stream, 1000, "");
    }
    let id = if attach.is_empty() {
        let mut book = host.book();
        book.next += 1;
        let id = format!("shell{:0>38}", book.next);
        book.shells.insert(id.clone(), b"$ ".to_vec());
        let delay = book.delay;
        drop(book);
        std::thread::sleep(delay);
        id
    } else {
        attach.clone()
    };
    let Some(history) = host.book().shells.get(&id).cloned() else {
        return close(
            stream,
            4410,
            "Terminal or profile expired; open a new terminal",
        );
    };
    meta(
        stream,
        json!({
            "shell": "zsh", "terminalId": id, "cwd": arg("cwd"),
            "reconnected": !attach.is_empty(), "truncated": false,
        }),
    );
    send(stream, 2, &history);
    let mut line = Vec::new();
    while let Some((kind, data)) = receive(stream) {
        let size = std::str::from_utf8(&data).ok().and_then(|t| {
            t.strip_prefix("\x1b[RESIZE:")?
                .strip_suffix(']')?
                .split_once(';')
        });
        if let Some((cols, rows)) = size {
            let size = (cols.parse().expect("cols"), rows.parse().expect("rows"));
            host.book().sizes.push(size);
            continue;
        }
        if kind == 8 {
            return;
        }
        host.book().typed.extend(&data);
        let mut out = Vec::new();
        for b in data {
            if b != b'\r' {
                line.push(b);
                out.push(b);
                continue;
            }
            match std::mem::take(&mut line).as_slice() {
                b"exit" => {
                    host.book().shells.remove(&id);
                    return close(stream, 4410, "Process exited");
                }
                // A reply the terminal typed by itself may come first.
                line if line.ends_with(b"drop") => return,
                b"ask" => out.extend(b"\x1b[6n"),
                other => {
                    if let Some(text) = other.strip_prefix(b"print:") {
                        out.extend(b"\r\n");
                        out.extend(text);
                    }
                }
            }
            out.extend(PROMPT.bytes());
        }
        if let Some(history) = host.book().shells.get_mut(&id) {
            history.extend(&out);
        }
        send(stream, 2, &out);
    }
}

pub(crate) fn send(stream: &mut impl Write, kind: u8, data: &[u8]) {
    let mut frame = vec![0x80 | kind];
    match u8::try_from(data.len()) {
        Ok(n) if n < 126 => frame.push(n),
        _ => {
            frame.push(126);
            frame.extend(u16::try_from(data.len()).expect("small").to_be_bytes());
        }
    }
    frame.extend(data);
    let _ = stream.write_all(&frame);
    let _ = stream.flush();
}

fn close(stream: &mut impl Write, code: u16, reason: &str) {
    let mut data = code.to_be_bytes().to_vec();
    data.extend(reason.bytes());
    send(stream, 8, &data);
}

/// Fills `buf`, waiting as long as the peer stays connected.
fn fill(stream: &mut impl Read, buf: &mut [u8]) -> Option<()> {
    let mut got = 0;
    while got < buf.len() {
        match stream.read(&mut buf[got..]) {
            Ok(0) => return None,
            Ok(n) => got += n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return None,
        }
    }
    Some(())
}

pub(crate) fn receive(stream: &mut impl Read) -> Option<(u8, Vec<u8>)> {
    let mut head = [0; 2];
    fill(stream, &mut head)?;
    let mut size = u64::from(head[1] & 0x7f);
    if size == 126 {
        let mut more = [0; 2];
        fill(stream, &mut more)?;
        size = u16::from_be_bytes(more).into();
    } else if size == 127 {
        let mut more = [0; 8];
        fill(stream, &mut more)?;
        size = u64::from_be_bytes(more);
    }
    let mut mask = [0; 4];
    fill(stream, &mut mask)?;
    let mut data = vec![0; size as usize];
    fill(stream, &mut data)?;
    for (i, b) in data.iter_mut().enumerate() {
        *b ^= mask[i % 4];
    }
    Some((head[0] & 15, data))
}

/// The handshake's proof: SHA-1 of the key and a fixed suffix, in base 64.
pub(crate) fn accept_key(key: &str) -> String {
    let mut data = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").into_bytes();
    let bits = data.len() as u64 * 8;
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend(bits.to_be_bytes());
    let mut h: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    for block in data.chunks(64) {
        let mut w: Vec<u32> = block
            .chunks(4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        for i in 16..80 {
            w.push((w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1));
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => ((b & c) | (!b & d), 0x5a827999),
                1 => (b ^ c ^ d, 0x6ed9eba1),
                2 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6_u32),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, next.wrapping_add(*word));
        }
        for (h, v) in h.iter_mut().zip([a, b, c, d, e]) {
            *h = h.wrapping_add(v);
        }
    }
    let bytes: Vec<u8> = h.iter().flat_map(|v| v.to_be_bytes()).collect();
    let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for part in bytes.chunks(3) {
        let at = |i: usize| u32::from(part.get(i).copied().unwrap_or(0));
        let word = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            let digit = table[(word >> (18 - 6 * i) & 63) as usize];
            out.push(if i <= part.len() {
                char::from(digit)
            } else {
                '='
            });
        }
    }
    out
}

#[test]
fn handshake_matches_the_published_example() {
    assert_eq!(
        accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
}
