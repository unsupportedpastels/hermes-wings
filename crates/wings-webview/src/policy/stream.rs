use std::path::Path;

use super::file_scope::{FileScopeContext, PathStyle, file_verdict, real_local_path};
use super::scheme::{FileGate, open_regular_nofollow, preview_request_path};

/// A satisfiable byte range of a `Range: bytes=` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteRange {
    /// No (usable) range: send the whole file with 200.
    Full,
    /// Send `start..=end` with 206.
    Partial { start: u64, end: u64 },
    /// 416 with `Content-Range: bytes */len`.
    Unsatisfiable,
}

/// The longest open-ended range (`bytes=N-`) served at once; media players
/// ask again from where the short answer ended.
pub const OPEN_RANGE_CHUNK: u64 = 8 * 1024 * 1024;

/// Parses one `Range` header against a file of `len` bytes (RFC 9110 §14).
/// Range units are matched case-insensitively (RFC 9110 §14.1); a missing,
/// malformed or multi-range header is ignored (whole file).
pub fn parse_range(header: Option<&str>, len: u64) -> ByteRange {
    let Some((unit, spec)) = header.and_then(|h| h.trim().split_once('=')) else {
        return ByteRange::Full;
    };
    if !unit.eq_ignore_ascii_case("bytes") {
        return ByteRange::Full;
    }
    if spec.contains(',') {
        return ByteRange::Full;
    }
    let Some((a, b)) = spec.trim().split_once('-') else {
        return ByteRange::Full;
    };
    let (a, b) = (a.trim(), b.trim());
    let num = |s: &str| {
        if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) {
            s.parse::<u64>().ok()
        } else {
            None
        }
    };
    match (a.is_empty(), b.is_empty()) {
        (true, true) => ByteRange::Full,
        (true, false) => match num(b) {
            None => ByteRange::Full,
            Some(0) => ByteRange::Unsatisfiable,
            Some(_) if len == 0 => ByteRange::Unsatisfiable,
            Some(n) => ByteRange::Partial {
                start: len.saturating_sub(n),
                end: len - 1,
            },
        },
        (false, open) => {
            let Some(start) = num(a) else {
                return ByteRange::Full;
            };
            let end = if open {
                start.saturating_add(OPEN_RANGE_CHUNK - 1)
            } else {
                match num(b) {
                    Some(e) if e >= start => e,
                    _ => return ByteRange::Full,
                }
            };
            if start >= len {
                ByteRange::Unsatisfiable
            } else {
                ByteRange::Partial {
                    start,
                    end: end.min(len - 1),
                }
            }
        }
    }
}

/// Content type by extension, like a browser's `file://` loader; unknown
/// types are left for WebKit to sniff (`application/octet-stream`).
pub fn mime_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" | "shtml" => "text/html",
        "xhtml" | "xht" => "application/xhtml+xml",
        "js" | "mjs" | "cjs" => "text/javascript",
        "css" => "text/css",
        "json" | "map" => "application/json",
        "txt" | "text" | "log" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "xml" => "application/xml",
        "svg" | "svgz" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" | "jpe" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        "heic" => "image/heic",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "wav" => "audio/wav",
        "oga" | "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "pdf" => "application/pdf",
        "wasm" => "application/wasm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => "application/octet-stream",
    }
}

/// The body of an allowed `hermes-preview:` response.
#[derive(Debug)]
pub enum PreviewBody {
    /// Generated in memory (a directory listing; small).
    Bytes(Vec<u8>),
    /// File bytes, read in chunks of at most [`OPEN_RANGE_CHUNK`].
    File(FileStream),
}

/// A file range read chunk by chunk, so no request shape (a whole file, a
/// closed or open range) ever holds more than one chunk in memory.
#[derive(Debug)]
pub struct FileStream {
    file: std::fs::File,
    remaining: u64,
}

impl FileStream {
    /// Bytes still to send.
    pub fn remaining(&self) -> u64 {
        self.remaining
    }
    /// The next chunk (at most [`OPEN_RANGE_CHUNK`] bytes), `Ok(None)` at the
    /// end of the range. A file that shrank under the response (fewer bytes
    /// than its announced `Content-Length`) is an error, never a short body.
    pub fn next_chunk(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        use std::io::Read;
        if self.remaining == 0 {
            return Ok(None);
        }
        let n = self.remaining.min(OPEN_RANGE_CHUNK) as usize;
        let mut buf = vec![0u8; n];
        self.file.read_exact(&mut buf)?;
        self.remaining -= n as u64;
        Ok(Some(buf))
    }
}

/// The head and body of one allowed request.
#[derive(Debug)]
pub struct PreviewResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: PreviewBody,
}

/// What a fully read response looked like; for tests and the recording mock,
/// which collect a [`PreviewResponse`] themselves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewServed {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Sent on every `hermes-preview:` response (files 200/206/416 and directory
/// listings) so local pages (and inherited `about:blank`/`data:` frames)
/// cannot start workers that bypass per-request gating
/// (Hermes Desktop (`preview-file-scope.ts:153-156,173-175`)).
pub const PREVIEW_CSP: &str = "worker-src 'none'";

/// Sent on every `hermes-preview:` response so local paths and spent `_hcap`
/// tokens never leak in outbound `Referer` headers.
pub const PREVIEW_REFERRER_POLICY: &str = "no-referrer";

/// One `hermes-preview:` request, end to end: the verdict
/// ([`preview_request_path`]), then the response head (`Content-Type`,
/// `Content-Length` = the range length, Range support with 206/416 and
/// `Accept-Ranges`) and a streamed body. `None` means refuse with a network
/// error. Runs on the handler's background queue; the body is read later, one
/// chunk per delivery.
pub fn open_preview_response(
    url: &str,
    main_frame: bool,
    range: Option<&str>,
    gate: &FileGate,
    ctx: &FileScopeContext,
) -> Option<PreviewResponse> {
    let path = preview_request_path(url, main_frame, gate, ctx)?;
    open_preview_path(&path, main_frame, range)
}

fn open_preview_path(
    path: &Path,
    main_frame: bool,
    range: Option<&str>,
) -> Option<PreviewResponse> {
    use std::io::{Seek, SeekFrom};
    let normalized = path.components().as_path();
    let before = std::fs::symlink_metadata(normalized).ok()?;
    if before.file_type().is_dir() {
        if !main_frame {
            return None;
        }
        let html = directory_listing_html_inner(normalized, MAX_DIRECTORY_ENTRIES, Some(&before))?
            .into_bytes();
        let headers = vec![
            (
                "Content-Type".to_string(),
                "text/html; charset=utf-8".to_string(),
            ),
            ("Cache-Control".to_string(), "no-cache".to_string()),
            (
                "Content-Security-Policy".to_string(),
                PREVIEW_CSP.to_string(),
            ),
            (
                "Referrer-Policy".to_string(),
                PREVIEW_REFERRER_POLICY.to_string(),
            ),
            ("Content-Length".to_string(), html.len().to_string()),
        ];
        return Some(PreviewResponse {
            status: 200,
            headers,
            body: PreviewBody::Bytes(html),
        });
    }
    let (mut file, opened) = open_regular_nofollow(normalized, &before)?;
    let len = opened.len();
    let mut headers = vec![
        (
            "Content-Type".to_string(),
            mime_for_path(normalized).to_string(),
        ),
        ("Accept-Ranges".to_string(), "bytes".to_string()),
        ("Cache-Control".to_string(), "no-cache".to_string()),
        (
            "Content-Security-Policy".to_string(),
            PREVIEW_CSP.to_string(),
        ),
        (
            "Referrer-Policy".to_string(),
            PREVIEW_REFERRER_POLICY.to_string(),
        ),
    ];
    let (status, start, count) = match parse_range(range, len) {
        ByteRange::Full => (200, 0, len),
        ByteRange::Partial { start, end } => {
            headers.push(("Content-Range".into(), format!("bytes {start}-{end}/{len}")));
            (206, start, end - start + 1)
        }
        ByteRange::Unsatisfiable => {
            headers.push(("Content-Range".into(), format!("bytes */{len}")));
            headers.push(("Content-Length".into(), "0".into()));
            return Some(PreviewResponse {
                status: 416,
                headers,
                body: PreviewBody::Bytes(Vec::new()),
            });
        }
    };
    file.seek(SeekFrom::Start(start)).ok()?;
    headers.push(("Content-Length".into(), count.to_string()));
    Some(PreviewResponse {
        status,
        headers,
        body: PreviewBody::File(FileStream {
            file,
            remaining: count,
        }),
    })
}

const MAX_DIRECTORY_ENTRIES: usize = 10_000;

fn same_dir_identity(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.file_type().is_dir() && b.file_type().is_dir() && a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(not(unix))]
    {
        a.file_type().is_dir() && b.file_type().is_dir()
    }
}

fn format_modified(modified: std::time::SystemTime) -> Option<String> {
    let ts = match modified.duration_since(std::time::SystemTime::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok()?,
        Err(e) => {
            let d = e.duration();
            let secs = if d.subsec_nanos() > 0 {
                d.as_secs().checked_add(1)?
            } else {
                d.as_secs()
            };
            i64::try_from(secs).ok()?.checked_neg()?
        }
    };
    let t = time::OffsetDateTime::from_unix_timestamp(ts).ok()?;
    Some(format!(
        "{}/{}/{}, {:02}:{:02}:{:02}",
        u8::from(t.month()),
        t.day(),
        t.year(),
        t.hour(),
        t.minute(),
        t.second()
    ))
}

/// Hermes Desktop's `file://` directory listing, which the guest shows for a
/// folder URL (`previewFilePinFor` pins a folder with `file: null`,
/// Hermes Desktop (`preview-file-scope.ts:110-111`), and `previewFileVerdict` allows
/// it as a top-level load, `:32-34`): "Index of <path>", a parent link, and
/// one row per entry (Name, Size, Date Modified), folders with a trailing
/// `/`. Names are listed as they are; opening a sensitive one is refused.
#[doc(hidden)]
pub fn directory_listing_html(dir: &Path) -> Option<String> {
    directory_listing_html_inner(dir, MAX_DIRECTORY_ENTRIES, None)
}

fn directory_listing_html_inner(
    dir: &Path,
    max_entries: usize,
    expected: Option<&std::fs::Metadata>,
) -> Option<String> {
    let dir = dir.components().as_path();
    let before = std::fs::symlink_metadata(dir).ok()?;
    if !before.file_type().is_dir() || expected.is_some_and(|e| !same_dir_identity(e, &before)) {
        return None;
    }
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&#39;")
    };
    const HREF: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    let mut rows: Vec<(bool, String, Option<u64>, Option<std::time::SystemTime>)> = Vec::new();
    let mut truncated = false;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        if rows.len() >= max_entries {
            truncated = true;
            break;
        }
        // Use symlink_metadata so symlinks never leak out-of-root target
        // existence, type, size, or modification time (L7).
        let meta = std::fs::symlink_metadata(e.path()).ok();
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let is_symlink = meta.as_ref().is_some_and(|m| m.file_type().is_symlink());
        let size = if is_dir || is_symlink {
            None
        } else {
            meta.as_ref().map(|m| m.len())
        };
        rows.push((
            is_dir,
            e.file_name().to_string_lossy().into_owned(),
            size,
            meta.and_then(|m| m.modified().ok()),
        ));
    }
    let after = std::fs::symlink_metadata(dir).ok()?;
    if !same_dir_identity(&before, &after) {
        return None;
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut title = dir.to_string_lossy().into_owned();
    if !title.ends_with('/') {
        title.push('/');
    }
    let mut html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Index of {t}</title></head><body><h1>Index of {t}</h1>\n<table><thead><tr><th>Name</th><th>Size</th><th>Date Modified</th></tr></thead><tbody>\n",
        t = esc(&title)
    );
    if dir.parent().is_some() {
        html.push_str(
            "<tr><td><a href=\"../\">[parent directory]</a></td><td></td><td></td></tr>\n",
        );
    }
    for (is_dir, name, size, modified) in rows {
        let href = format!(
            "{}{}",
            percent_encoding::utf8_percent_encode(&name, HREF),
            if is_dir { "/" } else { "" }
        );
        let shown = format!("{}{}", esc(&name), if is_dir { "/" } else { "" });
        let size = size.map(format_size).unwrap_or_default();
        let date = modified.and_then(format_modified).unwrap_or_default();
        html.push_str(&format!(
            "<tr><td><a href=\"{href}\">{shown}</a></td><td>{size}</td><td>{date}</td></tr>\n"
        ));
    }
    if truncated {
        html.push_str(&format!(
            "<tr><td colspan=\"3\">... listing truncated at {max_entries} entries</td></tr>\n"
        ));
    }
    html.push_str("</tbody></table></body></html>\n");
    Some(html)
}

/// Hermes Desktop's listing sizes: "0 B", "1.5 kB", "3.2 MB".
fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

/// Whether the gate lets a `file:` load through. A load no web view owns is
/// refused. Desktop: `installPreviewFileScope` `onBeforeRequest`,
/// Hermes Desktop (`preview-file-scope.ts:163-172`).
pub fn file_load_allowed(
    url: &str,
    main_frame: bool,
    gate: Option<&FileGate>,
    ctx: &FileScopeContext,
) -> bool {
    let Some(gate) = gate else { return false };
    let real = real_local_path(url, ctx).map(|p| p.to_string_lossy().into_owned());
    file_verdict(
        real.as_deref(),
        main_frame,
        gate.pin(),
        PathStyle::native(),
        ctx,
    )
}

#[cfg(test)]
mod tests {
    use super::{ByteRange, parse_range};

    #[test]
    fn parse_range_matches_bytes_unit_case_insensitively() {
        for hdr in ["BYTES=0-3", "Bytes=0-3", "bYtEs=0-3", "  BYTES=0-3  "] {
            assert_eq!(
                parse_range(Some(hdr), 10),
                ByteRange::Partial { start: 0, end: 3 },
                "{hdr}"
            );
        }
        assert_eq!(
            parse_range(Some("BYTES=-3"), 10),
            ByteRange::Partial { start: 7, end: 9 }
        );
        assert_eq!(
            parse_range(Some("Bytes=7-"), 10),
            ByteRange::Partial { start: 7, end: 9 }
        );
        assert_eq!(parse_range(Some("BYTES=10-"), 10), ByteRange::Unsatisfiable);
        for bad in ["bytes =0-3", "BYTES =0-3", "ITEMS=0-3", "é=0-3", "bytes0-3"] {
            assert_eq!(parse_range(Some(bad), 10), ByteRange::Full, "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn open_preview_path_refuses_symlinks_fifos_and_subresource_dirs() {
        use super::{PreviewBody, open_preview_path};
        use std::os::unix::fs::symlink;
        use std::path::PathBuf;
        use std::time::Duration;

        let base = std::env::temp_dir().join(format!(
            "wings-stream-nofollow-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let sub = base.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let file = base.join("hello.txt");
        std::fs::write(&file, b"hello").unwrap();
        let file_link = base.join("link.txt");
        let dir_link = base.join("link-dir");
        symlink(&file, &file_link).unwrap();
        symlink(&sub, &dir_link).unwrap();
        let dir_link_slash = PathBuf::from(format!("{}/", dir_link.display()));

        let ok = open_preview_path(&file, false, Some("bytes=1-3")).unwrap();
        assert_eq!(ok.status, 206);
        let PreviewBody::File(mut stream) = ok.body else {
            panic!("expected file body");
        };
        assert_eq!(
            stream.next_chunk().unwrap().as_deref(),
            Some(b"ell".as_slice())
        );

        assert!(open_preview_path(&sub, true, None).is_some());
        assert!(open_preview_path(&sub, false, None).is_none());
        assert!(open_preview_path(&file_link, true, None).is_none());
        assert!(open_preview_path(&file_link, false, None).is_none());
        assert!(open_preview_path(&dir_link, true, None).is_none());
        assert!(open_preview_path(&dir_link_slash, true, None).is_none());

        let fifo = base.join("pipe.txt");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let fifo_bg = fifo.clone();
        std::thread::spawn(move || {
            let _ = tx.send(open_preview_path(&fifo_bg, true, None).is_none());
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(15))
                .expect("FIFO must not block")
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn directory_listing_escapes_quotes_caps_entries_and_handles_extreme_mtime() {
        use super::{directory_listing_html, directory_listing_html_inner, format_modified};
        use std::time::{Duration, SystemTime};

        assert_eq!(
            format_modified(SystemTime::UNIX_EPOCH).as_deref(),
            Some("1/1/1970, 00:00:00")
        );
        assert_eq!(
            format_modified(SystemTime::UNIX_EPOCH - Duration::from_millis(1)).as_deref(),
            Some("12/31/1969, 23:59:59")
        );
        assert_eq!(
            format_modified(SystemTime::UNIX_EPOCH - Duration::from_secs(1)).as_deref(),
            Some("12/31/1969, 23:59:59")
        );
        assert_eq!(
            format_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(300_000_000_000)),
            None
        );
        if let Some(ancient) =
            SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(400_000_000_000))
        {
            assert_eq!(format_modified(ancient), None);
        }

        let base = std::env::temp_dir().join(format!(
            "wings-stream-dir-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let sub = base.join("o'dir");
        std::fs::create_dir_all(&sub).unwrap();
        let other = base.join("other");
        std::fs::create_dir_all(&other).unwrap();
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            std::fs::write(sub.join(name), b"hi").unwrap();
        }
        #[cfg(unix)]
        let tricky = "x'\"&<>%?#`.txt";
        #[cfg(not(unix))]
        let tricky = "x'&%#.txt";
        std::fs::write(sub.join(tricky), b"1").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let secret_name = other.join("very-long-target-name-1234567890.txt");
            symlink(&secret_name, sub.join("sym.txt")).unwrap();
            let dir_link = base.join("link-dir");
            symlink(&sub, &dir_link).unwrap();
            assert_eq!(directory_listing_html(&dir_link), None);
            assert_eq!(
                directory_listing_html(&std::path::PathBuf::from(format!(
                    "{}/",
                    dir_link.display()
                ))),
                None
            );
            assert_eq!(directory_listing_html(&dir_link.join(".")), None);
            let other_meta = std::fs::symlink_metadata(&other).unwrap();
            assert_eq!(
                directory_listing_html_inner(&sub, 10, Some(&other_meta)),
                None
            );
            use std::os::unix::ffi::OsStrExt;
            let raw_name = std::ffi::OsStr::from_bytes(b"bad-\xff.txt");
            let _ = std::fs::write(sub.join(raw_name), b"z");
        }

        let full = directory_listing_html(&sub).unwrap();
        assert!(full.contains("o&#39;dir/"), "{full}");
        assert!(full.contains("&#39;"), "{full}");
        assert!(!full.contains("o'dir"), "{full}");
        #[cfg(unix)]
        {
            assert!(
                full.contains("href=\"x%27%22%26%3C%3E%25%3F%23%60.txt\""),
                "{full}"
            );
            assert!(
                full.contains("<tr><td><a href=\"sym.txt\">sym.txt</a></td><td></td><td>"),
                "symlink must omit target-path length: {full}"
            );
        }

        let capped = directory_listing_html_inner(&sub, 2, None).unwrap();
        assert!(
            capped.contains("listing truncated at 2 entries"),
            "{capped}"
        );
        assert_eq!(capped.matches("<tr><td><a href=\"").count(), 3); // [parent] + 2 entries
        let _ = std::fs::remove_dir_all(&base);
    }
}
