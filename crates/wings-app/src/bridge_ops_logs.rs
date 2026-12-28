//! Host-side `getRecentLogs` and `revealLogs` bridge handlers.
//!
//! Shapes match `519585b:apps/desktop/src/global.d.ts`:
//! - `getRecentLogs: () => Promise<{ path: string; lines: string[] }>`
//! - `revealLogs: () => Promise<{ ok: boolean; path: string; error?: string }>`
//!
//! Both handlers refuse symlinks and non-regular files and stay inert while
//! `os_keychain_denied()` is active (so tests never inspect the host home dir).

use crate::runtime::sanitize_error_message;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use wings_platform::app_log;
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::guards::real_web_view_denied;
/// Maximum bytes read from the tail of `desktop.log` (256 KiB).
const MAX_READ_BYTES: u64 = 256 * 1024;
/// Maximum lines returned by `getRecentLogs` (also the default when omitted).
const MAX_LOG_LINES: usize = 500;
/// Minimum suffix length after `sk-` required to redact a standalone key-like token.
const MIN_SK_SUFFIX_LEN: usize = 3;
/// `O_NOFOLLOW | O_NONBLOCK` matching `wings_platform::app_log` without pulling in `libc`.
#[cfg(unix)]
pub(super) fn open_nofollow_nonblock() -> i32 {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => 0x0100 | 0x0004,
        ("linux", "aarch64" | "arm" | "powerpc" | "powerpc64") => 0o100000 | 0o4000,
        ("linux", "x86_64" | "x86" | "riscv64" | "loongarch64" | "s390x") => 0o400000 | 0o4000,
        _ => 0,
    }
}
fn os_denied() -> bool {
    os_keychain_denied() || real_web_view_denied() || wings_platform::real_web_view_denied()
}

/// Returns a redacted, bounded tail of `desktop.log`, or `{ path: "", lines: [] }`
/// when OS integration is denied, the log directory is unavailable, or the file
/// is missing/unsafe.
pub(crate) fn handle_get_recent_logs(args: &[Value]) -> Value {
    if os_denied() {
        return empty_logs();
    }
    let Some(dir) = app_log::log_dir() else {
        return empty_logs();
    };
    read_recent_logs_in(&dir, parse_line_limit(args))
}

/// Validates the `desktop.log` directory/file without following symlinks.
///
/// `wings-platform` has no background-thread `reveal_path` helper (and
/// `open_url_safely` strictly forbids `file://`), so this never fabricates
/// `{ ok: true }`. Instead it returns `ok: false` with the validated absolute
/// target `path` so the embedded bridge can hand off to `guest.dialog`
/// (`revealPath`), which runs `cx.reveal_path` on the GPUI UI thread.
pub(super) fn handle_reveal_logs() -> Value {
    if os_denied() {
        return reveal_err("Native log reveal is disabled while OS integration is denied.");
    }
    let Some(dir) = app_log::log_dir() else {
        return reveal_err("Log directory is unavailable.");
    };
    prepare_reveal_logs_in(&dir)
}
fn empty_logs() -> Value {
    json!({ "path": "", "lines": [] })
}
fn reveal_err(msg: &str) -> Value {
    json!({ "ok": false, "path": "", "error": msg })
}
fn parse_line_limit(args: &[Value]) -> usize {
    let raw = match args.first() {
        Some(v @ Value::Number(_)) => Some(v),
        Some(Value::Object(map)) => map.get("limit").or_else(|| map.get("lines")),
        _ => None,
    };
    let Some(Value::Number(num)) = raw else {
        return MAX_LOG_LINES;
    };
    if let Some(u) = num.as_u64() {
        usize::try_from(u)
            .unwrap_or(MAX_LOG_LINES)
            .min(MAX_LOG_LINES)
    } else if num.as_i64().is_some_and(|i| i < 0) {
        0
    } else {
        MAX_LOG_LINES
    }
}

pub(crate) fn is_real_dir(dir: &Path) -> bool {
    let dir = dir.components().as_path();
    dir.is_absolute() && fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_dir())
}

pub(crate) fn is_invalid_file_tail(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    raw.is_empty()
        || raw.contains('\0')
        || raw.ends_with(['/', '\\'])
        || raw.ends_with("/.")
        || raw.ends_with("\\.")
        || path.file_name().is_none()
}

pub(crate) fn open_regular_readonly(path: &Path) -> io::Result<(File, u64)> {
    let inv = |m| io::Error::new(io::ErrorKind::InvalidInput, m);
    if is_invalid_file_tail(path) {
        return Err(inv("path is not a regular file"));
    }
    let before = fs::symlink_metadata(path)?;
    if !before.file_type().is_file() {
        return Err(inv("path is not a regular file"));
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(open_nofollow_nonblock());
    }
    let file = opts.open(path)?;
    let opened = file.metadata()?;
    if !opened.file_type().is_file() {
        return Err(inv("path is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != before.dev() || opened.ino() != before.ino() {
            return Err(inv("path changed while opening"));
        }
    }
    Ok((file, opened.len()))
}
fn read_recent_logs_in(dir: &Path, limit: usize) -> Value {
    let dir = dir.components().as_path();
    if !is_real_dir(dir) {
        return empty_logs();
    }
    let path = app_log::log_path_in(dir);
    let Ok((mut file, len)) = open_regular_readonly(&path) else {
        return empty_logs();
    };
    let clamped = limit.min(MAX_LOG_LINES);
    if clamped == 0 || len == 0 {
        return json!({ "path": path.to_string_lossy(), "lines": [] });
    }
    let truncated = len > MAX_READ_BYTES;
    let start = len.saturating_sub(MAX_READ_BYTES);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return empty_logs();
    }
    let mut buf = Vec::with_capacity(usize::try_from(len.min(MAX_READ_BYTES)).unwrap_or(0));
    if file.take(MAX_READ_BYTES).read_to_end(&mut buf).is_err() {
        return empty_logs();
    }
    let slice = if truncated {
        match buf.iter().position(|&b| b == b'\n') {
            Some(idx) => &buf[idx + 1..],
            None => {
                &buf[buf
                    .iter()
                    .take(3)
                    .take_while(|&&b| (b & 0xc0) == 0x80)
                    .count()..]
            }
        }
    } else {
        &buf
    };
    let text = String::from_utf8_lossy(slice);
    let all: Vec<&str> = text.lines().collect();
    let skip = all.len().saturating_sub(clamped);
    let lines: Vec<String> = all[skip..]
        .iter()
        .map(|line| redact_log_line(line))
        .collect();
    json!({ "path": path.to_string_lossy(), "lines": lines })
}
fn prepare_reveal_logs_in(dir: &Path) -> Value {
    let dir = dir.components().as_path();
    if !dir.is_absolute() {
        return reveal_err("Log directory path must be absolute.");
    }
    let Ok(dir_meta) = fs::symlink_metadata(dir) else {
        return reveal_err("Log directory does not exist.");
    };
    if !dir_meta.file_type().is_dir() {
        return reveal_err("Log directory is not a regular directory.");
    }
    let log_path = app_log::log_path_in(dir);
    let target = match fs::symlink_metadata(&log_path) {
        Ok(meta) if meta.file_type().is_file() => log_path,
        Ok(_) => return reveal_err("Log file is not a regular file."),
        Err(err) if err.kind() == io::ErrorKind::NotFound => dir.to_path_buf(),
        Err(_) => return reveal_err("Log file could not be inspected."),
    };
    let Some(target_str) = target.to_str() else {
        return reveal_err("Log path is not valid UTF-8.");
    };
    if target_str.contains('\0') {
        return reveal_err("Log path contains invalid characters.");
    }
    json!({
        "ok": false,
        "path": target_str,
        "error": "Log reveal requires the host dialog.",
    })
}

const AUTH_SCHEMES: &str = "bearer|basic|token|apikey|api-key|digest|oauth|dpop|hoba|negotiate|\
ntlm|vapid|aws4-hmac-sha256|hmac|hawk|scram-sha-256|scram-sha-1";
const EXTRA_SECRET_KEYS: &str = "api-key|x-auth-token|x-access-token|cf-access-client-secret|\
cf-access-jwt-assertion|private_key|oauth_token|auth_token|session_id|sessionid|passphrase|passwd";

fn redact_log_line(line: &str) -> String {
    let up = line.to_ascii_uppercase();
    if up.contains("-----BEGIN ") && up.contains("PRIVATE KEY-----") {
        return "[redacted]".to_owned();
    }
    let hdr = redact_sensitive_headers(line);
    let base = sanitize_error_message(&hdr, &[]);
    let keys = redact_standalone_secrets(&base);
    let mut redacted = redact_host_paths(&keys);
    if redacted.chars().any(char::is_control) {
        redacted.retain(|c| !c.is_control());
    }
    redacted
}
fn is_key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}
fn skip_quoted(b: &[u8], start: usize) -> usize {
    let q = b[start];
    let mut i = start + 1;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += if b[i + 1].is_ascii() { 2 } else { 1 };
        } else if b[i] == q {
            return i + 1;
        } else {
            i += 1;
        }
    }
    b.len()
}
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
fn scan_while(b: &[u8], mut i: usize, pred: impl Fn(u8) -> bool) -> usize {
    while i < b.len() && pred(b[i]) {
        i += 1;
    }
    i
}
fn scan_ws(b: &[u8], i: usize) -> usize {
    scan_while(b, i, |c| matches!(c, b' ' | b'\t'))
}
fn is_val_stop(c: u8) -> bool {
    c.is_ascii_whitespace() || matches!(c, b'}' | b']' | b')' | b'>')
}
fn redact_sensitive_headers(text: &str) -> String {
    let b = text.as_bytes();
    let (mut out, mut i) = (String::with_capacity(text.len()), 0);
    while i < b.len() {
        if !b[i].is_ascii() || !is_key_byte(b[i]) {
            let ch = text[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let ke = scan_while(b, i, is_key_byte);
        let key = &text[i..ke];
        let sep = scan_while(b, ke, |c| matches!(c, b'"' | b'\''));
        let is_cookie =
            key.eq_ignore_ascii_case("cookie") || key.eq_ignore_ascii_case("set-cookie");
        let is_auth = key.eq_ignore_ascii_case("authorization")
            || key.eq_ignore_ascii_case("proxy-authorization");
        let is_extra = EXTRA_SECRET_KEYS
            .split('|')
            .any(|k| key.eq_ignore_ascii_case(k));
        if sep >= b.len() || !matches!(b[sep], b':' | b'=') || !(is_cookie || is_auth || is_extra) {
            out.push_str(key);
            i = ke;
            continue;
        }
        let vs = scan_ws(b, sep + 1);
        out.push_str(&text[i..vs]);
        if vs >= b.len() {
            return out;
        }
        if matches!(b[vs], b'"' | b'\'') {
            let end = skip_quoted(b, vs);
            let closed = end > vs + 1 && b[end - 1] == b[vs];
            out.push(b[vs] as char);
            if (if closed { end - 1 } else { end }) > vs + 1 {
                out.push_str("[redacted]");
            }
            if closed {
                out.push(b[vs] as char);
            }
            i = end;
            continue;
        }
        let mut end = scan_while(b, vs, |c| {
            !is_val_stop(c) && !(is_extra && matches!(c, b',' | b';' | b'&'))
        });
        if is_cookie {
            while end > vs && b[end - 1] == b';' {
                let sp = scan_ws(b, end);
                if sp >= b.len() || is_val_stop(b[sp]) {
                    break;
                }
                end = scan_while(b, sp, |c| !is_val_stop(c));
            }
        } else if is_auth
            && AUTH_SCHEMES.split('|').any(|s| {
                text[vs..end]
                    .trim_end_matches([',', ';'])
                    .eq_ignore_ascii_case(s)
            })
        {
            let sp = scan_ws(b, end);
            if sp < b.len() && !is_val_stop(b[sp]) {
                end = sp;
                loop {
                    while end < b.len() && !is_val_stop(b[end]) {
                        end = if matches!(b[end], b'"' | b'\'') {
                            skip_quoted(b, end)
                        } else {
                            end + 1
                        };
                    }
                    let nx = scan_ws(b, end);
                    if end == vs
                        || !matches!(b[end - 1], b',' | b';')
                        || nx >= b.len()
                        || is_val_stop(b[nx])
                    {
                        break;
                    }
                    end = nx;
                }
            }
        }
        let mut core_end = end;
        while core_end > vs && matches!(b[core_end - 1], b',' | b';' | b'.') {
            core_end -= 1;
        }
        if core_end > vs {
            out.push_str("[redacted]");
            out.push_str(&text[core_end..end]);
        }
        i = end;
    }
    out
}
fn secret_token_end(b: &[u8], i: usize) -> Option<usize> {
    let rem = &b[i..];
    if rem.len() > 3 && rem[..3].eq_ignore_ascii_case(b"sk-") {
        let mut e = scan_while(b, i + 3, |c| is_key_byte(c) || c == b'.');
        while e > i + 3 && b[e - 1] == b'.' {
            e -= 1;
        }
        return (e - (i + 3) >= MIN_SK_SUFFIX_LEN).then_some(e);
    }
    let prefixes = "github_pat_:8|ghp_:8|gho_:8|ghu_:8|ghs_:8|ghr_:8|AIza:16|xoxb-:8|xoxp-:8|xoxa-:8|xoxr-:8|xoxs-:8|xoxc-:8|xoxd-:8|xoxe-:8|hf_:12";
    for spec in prefixes.split('|') {
        let (pfx, min) = spec.split_once(':')?;
        let min_len: usize = min.parse().ok()?;
        if rem.starts_with(pfx.as_bytes()) {
            let cookie = pfx == "xoxd-"; // URL-encoded base64
            let val = |c: u8| is_key_byte(c) || (cookie && b"%+/=".contains(&c));
            let e = scan_while(b, i + pfx.len(), val);
            return (e - (i + pfx.len()) >= min_len).then_some(e);
        }
    }
    if rem.len() >= 20
        && (rem.starts_with(b"AKIA") || rem.starts_with(b"ASIA"))
        && rem[4..20]
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && !rem.get(20).copied().is_some_and(is_word_byte)
    {
        return Some(i + 20);
    }
    if rem.starts_with(b"eyJ") {
        let p1 = scan_while(b, i + 3, is_key_byte);
        if p1 - i >= 7 && b.get(p1) == Some(&b'.') && b[p1 + 1..].starts_with(b"eyJ") {
            let p2 = scan_while(b, p1 + 4, is_key_byte);
            if p2 - (p1 + 1) >= 7 && b.get(p2) == Some(&b'.') {
                let p3 = scan_while(b, p2 + 1, is_key_byte);
                return (p3 - (p2 + 1) >= 4).then_some(p3);
            }
        }
    }
    None
}
fn redact_standalone_secrets(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let boundary = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if boundary && let Some(end) = secret_token_end(bytes, i) {
            out.push_str("[redacted]");
            i = end;
            continue;
        }
        let ch = text[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}
fn redact_host_paths(text: &str) -> String {
    let b = text.as_bytes();
    let (mut out, mut i) = (String::with_capacity(text.len()), 0);
    let is_end = |c: u8| {
        c.is_ascii_whitespace()
            || matches!(
                c,
                b'"' | b'\'' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'<' | b'>' | b',' | b';'
            )
    };
    while i < b.len() {
        let boundary = i == 0
            || !(b[i - 1].is_ascii_alphanumeric() || matches!(b[i - 1], b'_' | b'/' | b'\\'));
        let rem = &b[i..];
        let win_users = rem.len() > 9
            && rem[0].is_ascii_alphabetic()
            && rem[1] == b':'
            && matches!(rem[2], b'\\' | b'/')
            && rem[3..8].eq_ignore_ascii_case(b"users")
            && matches!(rem[8], b'\\' | b'/');
        let hit = boundary
            && ((rem.len() > 7 && rem[..7].eq_ignore_ascii_case(b"file://"))
                || (rem.len() > 6 && rem.starts_with(b"/home/"))
                || (rem.len() > 7 && rem.starts_with(b"/Users/"))
                || (rem.len() > 6 && rem.starts_with(b"/root/"))
                || win_users);
        if hit {
            let mut end = i;
            while end < b.len() && !is_end(b[end]) {
                end += 1;
            }
            while end > i && matches!(b[end - 1], b'.' | b':' | b'!' | b'?') {
                end -= 1;
            }
            out.push_str("[redacted]");
            i = end;
            continue;
        }
        let ch = text[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install_test_guards;
    use std::fmt::Write as _;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let dir = std::env::temp_dir().join(format!("wings-bridge-logs-{tag}-{pid}-{n}"));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp log dir");
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn lines_of(val: &Value) -> Vec<String> {
        let a = val["lines"].as_array().unwrap();
        a.iter().map(|v| v.as_str().unwrap().to_owned()).collect()
    }
    #[test]
    fn handlers_stay_inert_when_test_guards_deny_os_access() {
        install_test_guards();
        assert!(os_keychain_denied() && handle_get_recent_logs(&[]) == empty_logs());
        let rev = handle_reveal_logs();
        let has_err = rev["error"].as_str().is_some_and(|s| !s.is_empty());
        assert!(rev["ok"] == false && rev["path"] == "" && has_err);
        let up = super::super::GatewayPortalUpstream::offline();
        let bc = |m| super::super::handle_bridge_call(&up, m, &[]).unwrap();
        assert!(bc("getRecentLogs") == empty_logs());
        let rd = bc("revealLogs");
        assert!(rd["ok"] == false && rd["path"] == "");
    }
    #[test]
    fn recent_logs_tails_and_clamps_line_limit() {
        let dir = TempDir::new("tail");
        let path = app_log::log_path_in(&dir.0);
        let mut body = String::new();
        for i in 0..620 {
            let _ = writeln!(body, "[gateway] entry-{i}");
        }
        fs::write(&path, &body).unwrap();
        let tail = |a: &[Value]| lines_of(&read_recent_logs_in(&dir.0, parse_line_limit(a)));
        let def = read_recent_logs_in(&dir.0, parse_line_limit(&[]));
        let dl = lines_of(&def);
        assert_eq!(def["path"], path.to_string_lossy().as_ref());
        assert_eq!(
            (dl.len(), &dl[0][..]),
            (MAX_LOG_LINES, "[gateway] entry-120")
        );
        assert_eq!(dl[dl.len() - 1], "[gateway] entry-619");
        let e = |n: &[u32]| {
            n.iter()
                .map(|i| format!("[gateway] entry-{i}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(tail(&[json!(3)]), e(&[617, 618, 619]));
        assert_eq!(tail(&[json!({"limit": 2})]), e(&[618, 619]));
        assert_eq!(tail(&[json!(9_999)]).len(), MAX_LOG_LINES);
        assert!(tail(&[json!(0)]).is_empty() && tail(&[json!(-5)]).is_empty());
    }
    #[test]
    fn recent_logs_bounds_read_to_last_256_kib() {
        let dir = TempDir::new("bound");
        let path = app_log::log_path_in(&dir.0);
        let pad = "x".repeat(300 * 1024);
        fs::write(&path, format!("old-line-marker\n{pad}\ntail-1\ntail-2\n")).unwrap();
        let lines = lines_of(&read_recent_logs_in(&dir.0, 10));
        assert!(!lines.iter().any(|l| l.contains("old-line-marker")));
        assert_eq!(lines, ["tail-1", "tail-2"]);
        fs::write(&path, "y".repeat(300 * 1024)).unwrap();
        let sl = lines_of(&read_recent_logs_in(&dir.0, 10));
        assert_eq!((sl.len(), sl[0].len()), (1, MAX_READ_BYTES as usize));
        for suffix in ["", "aa"] {
            fs::write(&path, format!("{}{suffix}", "€".repeat(100_000))).unwrap();
            let g = &lines_of(&read_recent_logs_in(&dir.0, 10))[0];
            assert!(g.starts_with('€') && !g.contains('\u{fffd}') && g.len() <= 262_144);
        }
    }
    #[test]
    fn recent_logs_handles_missing_and_relative_paths() {
        let d = TempDir::new("missing");
        let ps = [
            d.0.as_path(),
            &d.0.join("absent"),
            Path::new("relative/logs"),
        ];
        assert!(
            ps.iter()
                .all(|p| read_recent_logs_in(p, 50) == empty_logs())
        );
    }
    #[cfg(unix)]
    #[test]
    fn recent_logs_and_reveal_refuse_symlinks() {
        use std::os::unix::fs::symlink as sl;
        let chk = |p: &Path| {
            let r = prepare_reveal_logs_in(p);
            assert!(
                read_recent_logs_in(p, 10) == empty_logs() && r["ok"] == false && r["path"] == ""
            );
        };
        let d = TempDir::new("sym-file");
        let sec = d.0.join("secret.txt");
        fs::write(&sec, "top-secret-contents\n").unwrap();
        sl(&sec, app_log::log_path_in(&d.0)).unwrap();
        chk(&d.0);
        let parent = TempDir::new("sym-dir");
        let (real, link) = (parent.0.join("real"), parent.0.join("link"));
        fs::create_dir(&real).unwrap();
        fs::write(app_log::log_path_in(&real), "hidden\n").unwrap();
        sl(&real, &link).unwrap();
        let ls = format!("{}/", link.display());
        for p in [link.as_path(), Path::new(&ls), &link.join(".")] {
            assert!(!is_real_dir(p));
            chk(p);
        }
        let dang = TempDir::new("sym-dangling");
        sl(dang.0.join("missing.txt"), app_log::log_path_in(&dang.0)).unwrap();
        chk(&dang.0);
    }

    #[test]
    fn reveal_logs_returns_validated_target_without_fabricating_ok() {
        let dir = TempDir::new("reveal");
        let missing = prepare_reveal_logs_in(&dir.0.join("absent"));
        assert!(missing["ok"] == false && missing["path"] == "");
        let dir_only = prepare_reveal_logs_in(&dir.0);
        assert!(dir_only["ok"] == false && dir_only["path"] == dir.0.to_string_lossy().as_ref());
        let log_path = app_log::log_path_in(&dir.0);
        fs::write(&log_path, "[gateway] connected\n").expect("write log");
        let wf = prepare_reveal_logs_in(&dir.0);
        assert!(wf["ok"] == false && wf["path"] == log_path.to_string_lossy().as_ref());
        assert!(wf["error"].as_str().is_some_and(|s| !s.is_empty()));
    }

    #[test]
    fn recent_logs_redacts_bearer_token_sk_and_authorization_substrings() {
        let dir = TempDir::new("redact");
        let path = app_log::log_path_in(&dir.0);
        let fake_sk = ["sk", "demo", "9876543210abcdefghij"].join("-");
        let fake_sk_upper = ["SK", "TEST", "ABC123XYZ"].join("-");
        let content = format!(
            "auth header Bearer bearer-secret-val ok\n\
             GET /ws?token=query-secret-val&mode=1\n\
             Authorization: Bearer auth-secret-val\n\
             Authorization: raw-auth-val\n\
             provider key={fake_sk}. and {fake_sk_upper}\n\
             safe disk-12345 task-runner sk-SK\n\
             ctrl\x1b[31m\x00keep\n"
        );
        fs::write(&path, content).expect("write sensitive log");

        let lines = lines_of(&read_recent_logs_in(&dir.0, 20));
        assert_eq!(lines.len(), 7);
        let joined = lines.join("\n");
        let bad = [
            "bearer-secret-val",
            "query-secret-val",
            "auth-secret-val",
            "raw-auth-val",
            &fake_sk,
            &fake_sk_upper,
        ];
        assert!(bad.into_iter().all(|s| !joined.contains(s)), "{joined}");
        assert!(
            lines[4].contains("[redacted].") && lines[5] == "safe disk-12345 task-runner sk-SK"
        );
        assert!(!lines[6].contains('\x1b') && !lines[6].contains('\0'));
    }

    #[test]
    fn recent_logs_redacts_cookies_schemes_provider_keys_and_host_paths() {
        let gh = ["ghp", "demo1234567890abcdef1234567890abcdef"].join("_");
        let aws = ["AK", "IAIOSFODNN7DEMO123"].join("");
        let gkey = ["AI", "zaSyDemo1234567890abcdefghijklmnopq"].join("");
        let slk = ["xox", "d-1234567890%2Bdemo%3D"].join("");
        let hf = ["hf", "demo1234567890abcdef1234567890"].join("_");
        let jwt = ["eyJhbGciOi", "eyJzdWIiOi", "sigval1234"].join(".");
        let pem = ["-----BEGIN ", "RSA PRIVATE KEY-----"].join("");
        let h_cfg = ["/", "home/alice/.", "hermes/config.yaml"].join("");
        let m_cfg = ["/", "Users/bob/.", "hermes/state.db"].join("");
        let r_cfg = ["/", "root/.ssh/id_demo"].join("");
        let w_cfg = ["C:\\Users\\carol\\.", "hermes\\cfg"].join("");
        let f_url = ["file://", "/Users/bob/notes.txt"].join("");
        let auth_k = "Authorization";
        let cookie_k = "Cookie";
        let lines = [
            format!("{cookie_k}: sid=c1val; csrf=c2val; prefs=1 ok"),
            format!("{cookie_k}:a=c3val;b=c4val"),
            r#"{"cookie":"s=c5val; t=c6val","ok":true}"#.into(),
            format!("{auth_k}: Token tok-scheme-val ok"),
            format!("{auth_k}: Digest username=\"u\", response=\"dig-resp-val\""),
            "api-key=ak-dash-val cf-access-client-secret: cf-sec-val".into(),
            format!("keys {gh} {aws} {gkey} {slk} {hf} {jwt}"),
            pem,
            format!("paths {h_cfg}: {m_cfg}. {r_cfg} {w_cfg} {f_url}"),
        ];
        let out: Vec<String> = lines.iter().map(|l| redact_log_line(l)).collect();
        let joined = out.join("\n");
        let bads = "c1val|c2val|c3val|c4val|c5val|c6val|tok-scheme-val|dig-resp-val|ak-dash-val|cf-sec-val|PRIVATE KEY|alice|bob|carol|id_demo|notes.txt";
        for bad in bads
            .split('|')
            .chain([&gh, &aws, &gkey, &slk, &hf, &jwt].map(String::as_str))
        {
            assert!(!joined.contains(bad), "leaked {bad} in {joined}");
        }
        assert!(out[0].ends_with("ok") && out[2].contains(r#""ok":true"#));
        assert!(out[3].ends_with("ok") && out[7] == "[redacted]");
        for ok in [
            "GET /api/v1/users/list ok",
            "GET https://example.test/Users/public",
        ] {
            assert_eq!(redact_log_line(ok), ok);
        }
        let dir = TempDir::new("sparse");
        let mut f = File::create(app_log::log_path_in(&dir.0)).unwrap();
        f.set_len(16 * 1024 * 1024).unwrap();
        f.seek(SeekFrom::End(0)).unwrap();
        std::io::Write::write_all(&mut f, b"\nsparse-tail-1\nsparse-tail-2\n").unwrap();
        assert_eq!(
            lines_of(&read_recent_logs_in(&dir.0, 5)),
            ["sparse-tail-1", "sparse-tail-2"]
        );
    }
    #[test]
    fn connection_store_hardening_rejects_symlinks_bad_urls_and_ssh_args() {
        use crate::upstream::connection_store as cs;
        use std::{collections::BTreeMap as Map, sync::Arc};
        use wings_protocol::credentials::CredentialStore;
        let d = TempDir::new("cs-h");
        let (real, miss) = (d.0.join("real"), d.0.join("absent"));
        fs::create_dir_all(&real).unwrap();
        fs::write(
            real.join(cs::CONNECTIONS_FILE_NAME),
            r#"{"version":2,"connections":[]}"#,
        )
        .unwrap();
        let (ld_r, aw) = (cs::load_registry_from, cs::atomic_write_0600);
        assert!(ld_r(&miss.join("c.json")).unwrap().entries.is_empty());
        let (cf, mc) = (real.join(cs::CONNECTIONS_FILE_NAME), miss.join("c.json"));
        let (sl, bs) = (
            format!("{}/", real.display()),
            format!("{}\\.", cf.display()),
        );
        let (df, dm) = (cf.join("."), mc.join("."));
        for p in [Path::new("rel/c.json"), Path::new(""), Path::new(&sl)]
            .into_iter()
            .chain([df.as_path(), dm.as_path(), Path::new(&bs)])
        {
            assert!(ld_r(p).is_err() && aw(p, b"{}").is_err());
        }
        let (sf, sm) = (format!("{}/", cf.display()), format!("{}/", mc.display()));
        let ro = |p| open_regular_readonly(p).unwrap_err().kind() == io::ErrorKind::InvalidInput;
        assert!(
            [df.as_path(), dm.as_path(), Path::new(&sf), Path::new(&sm)]
                .into_iter()
                .all(ro)
        );
        assert!(!mc.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink as sl};
            use wings_protocol::credentials::{CREDENTIALS_FILE, POLICY_FILE};
            let (ld, dl, dt) = (d.0.join("ld"), d.0.join("dl"), d.0.join("dt"));
            sl(&real, &ld).unwrap();
            sl(&dt, &dl).unwrap();
            let (lds, cf) = (format!("{}/", ld.display()), cs::CONNECTIONS_FILE_NAME);
            for p in [ld.join(cf), ld.join(".").join(cf), dl.join(cf)] {
                assert!(ld_r(&p).is_err() && aw(&p, b"{}").is_err());
            }
            for p in [ld.as_path(), Path::new(&lds)] {
                assert!(!cs::has_token_files(p, false) && cs::ensure_store_policy(p).is_err());
            }
            let (td, of, ok) = (d.0.join("tok"), d.0.join("out"), d.0.join("ok"));
            fs::create_dir_all(&td).unwrap();
            fs::write(&of, b"{}").unwrap();
            sl(&of, td.join(CREDENTIALS_FILE)).unwrap();
            sl(&of, td.join(POLICY_FILE)).unwrap();
            assert!(!dt.exists() && !cs::has_token_files(&td, false));
            assert!(!cs::has_token_files(&td, true) && cs::ensure_store_policy(&td).is_err());
            cs::ensure_store_policy(&ok).unwrap();
            let md = fs::metadata(ok.join(POLICY_FILE)).unwrap();
            fs::write(ok.join(CREDENTIALS_FILE), b"{}").unwrap();
            assert!(md.permissions().mode() & 0o777 == 0o600 && cs::has_token_files(&ok, true));
        }
        let kc = Arc::new(wings_protocol::credentials::RecordingKeychain::default());
        let mut st = CredentialStore::with_keychain(d.0.join("kc"), kc);
        let bu = "|file:///etc/passwd|ftp://e.test|https://|https://e.test/a\nb";
        let put = cs::store_token_with_store;
        let u1 = ["https://u:", "sec@/"].concat();
        assert!(
            bu.split('|')
                .chain([u1.as_str()])
                .all(|u| put(&mut st, u, false, "t").is_err())
        );
        let u2 = ["https://u:", "sec@h/?t=1"].concat();
        assert!(!cs::host_label(&u1, "remote").contains("sec"));
        let mut pa = cs::PendingConnectionApply::default();
        (pa.url, pa.token) = (u2, "s".into());
        let dbg = format!("{pa:?}");
        assert!(!dbg.contains("sec") && !dbg.contains("?t=1"));
        let mut c = cs::SavedConnection::default();
        (c.id, c.kind, c.url) = ("r".into(), "remote".into(), u1);
        let mut s = cs::ConnectionStore::with_dir(d.0.join("ssh"));
        assert!(s.save_all(vec![c.clone()]).is_ok() && !s.get("r").unwrap().url.contains("sec"));
        (c.id, c.kind, c.url) = ("s".into(), "ssh".into(), "-oProxyCommand=id".into());
        assert!(s.save_all(vec![c.clone()]).is_err());
        c.url = "h.example.test".into();
        let mut bad_ex = |f: fn(&mut cs::ConnectionExtras)| {
            let mut e = cs::ConnectionExtras::default();
            f(&mut e);
            let m = Map::from([("s".into(), e)]);
            assert!(s.save_all_with_extras(vec![c.clone()], m, None).is_err());
        };
        bad_ex(|e| e.ssh_user = Some("-oX=1".into()));
        bad_ex(|e| e.ssh_user = Some("a b".into()));
        bad_ex(|e| e.ssh_key_path = Some("~/.ssh/k\nx".into()));
        bad_ex(|e| e.ssh_remote_hermes_path = Some("/bin/h\0".into()));
        let fd = cs::SavedConnection::from_desktop_json;
        assert!(fd(&json!({"id":"x","kind":"ssh","host":"-oX=1"})).is_none());
        let pj = json!({"id":"x","kind":"ssh","host":"h","user":"-oX","keyPath":"a\nb","remoteHermesPath":"c\nd"});
        assert!(fd(&pj).unwrap().1.is_empty());
    }
}
