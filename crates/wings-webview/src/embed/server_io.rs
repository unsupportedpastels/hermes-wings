//! Loopback socket response writers and confined regular-file reader for [`super`].

use std::fs;
use std::io::{ErrorKind, Read, Write};
// wings:loopback-only
use std::net::TcpStream;
use std::path::Path;

use super::super::http::reason_phrase;
use super::BODY_RESERVE_CAP;

pub(crate) fn read_regular_capped(path: &Path, max_bytes: u64) -> Result<Vec<u8>, u16> {
    let norm = path.components().as_path();
    let before = fs::symlink_metadata(norm).map_err(|_| 404u16)?;
    if before.file_type().is_symlink() {
        return Err(403);
    }
    if !before.file_type().is_file() {
        return Err(404);
    }
    let file = crate::policy::key_open_options()
        .read(true)
        .open(norm)
        .map_err(|e| u16::from(e.kind() == ErrorKind::NotFound) + 403)?;
    let opened = file.metadata().map_err(|_| 404u16)?;
    if !opened.file_type().is_file() {
        return Err(404);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != before.dev() || opened.ino() != before.ino() {
            return Err(403);
        }
    }
    if opened.len() > max_bytes {
        return Err(413);
    }
    let mut buf = Vec::with_capacity((opened.len().min(BODY_RESERVE_CAP as u64)) as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|_| 404u16)?;
    (buf.len() as u64 <= max_bytes).then_some(buf).ok_or(413)
}

pub(in super::super) fn write_status(
    stream: &mut TcpStream, // wings:loopback-only
    code: u16,
    reason: &str,
    extra_header: Option<&str>,
) -> std::io::Result<()> {
    write_status_opt(stream, code, reason, extra_header, false)
}

pub(in super::super) fn write_status_opt(
    stream: &mut TcpStream, // wings:loopback-only
    code: u16,
    reason: &str,
    extra_header: Option<&str>,
    omit_body: bool,
) -> std::io::Result<()> {
    let extra = extra_header.map(|h| format!("{h}\r\n")).unwrap_or_default();
    let body = format!("{code} {reason}\n");
    write_resp(
        stream,
        (code, reason),
        "text/plain; charset=utf-8",
        &extra,
        body.as_bytes(),
        omit_body,
    )
}

pub(in super::super) fn write_json_error(
    stream: &mut TcpStream, // wings:loopback-only
    code: u16,
    error_code: &str,
) -> std::io::Result<()> {
    write_json_error_opt(stream, code, error_code, false)
}

pub(in super::super) fn write_json_error_opt(
    stream: &mut TcpStream, // wings:loopback-only
    code: u16,
    error_code: &str,
    omit_body: bool,
) -> std::io::Result<()> {
    let body = format!("{{\"error\":\"{error_code}\"}}");
    write_resp(
        stream,
        (code, reason_phrase(code)),
        "application/json; charset=utf-8",
        "Cache-Control: no-store\r\n",
        body.as_bytes(),
        omit_body,
    )
}

pub(in super::super) fn write_resp(
    stream: &mut TcpStream, // wings:loopback-only
    (code, reason): (u16, &str),
    content_type: &str,
    extra: &str,
    body: &[u8],
    omit_body: bool,
) -> std::io::Result<()> {
    let no_body = matches!(code, 204 | 304);
    let len = if no_body {
        String::new()
    } else {
        format!("Content-Length: {}\r\n", body.len())
    };
    let header = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {content_type}\r\n{len}{extra}\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\nX-Frame-Options: DENY\r\n\
         Connection: close\r\n\r\n"
    );
    stream.write_all(header.as_bytes())?;
    if !omit_body && !no_body && !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}
