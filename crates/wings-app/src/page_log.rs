//! What the embedded pages report to the app log: `logLine` and `reportRendererError`.
//!
//! A page's own words can hold anything a user typed or a server answered, so they are never
//! copied. A line is put together from names, numbers and phrases listed here.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wings_platform::app_log;

/// Lines written per [`WINDOW`]; a page that fails in a loop must not fill the log.
const MAX_LINES: u32 = 20;
const WINDOW: Duration = Duration::from_secs(60);
/// How much of a report is read.
const MAX_READ_CHARS: usize = 6_000;
const MAX_NAME_CHARS: usize = 40;
const MAX_PLACES: usize = 6;

const ERRORS: [&str; 16] = [
    "AbortError",
    "ChunkLoadError",
    "DataCloneError",
    "GatewayError",
    "InvalidStateError",
    "NetworkError",
    "NotAllowedError",
    "NotFoundError",
    "QuotaExceededError",
    "RangeError",
    "ReferenceError",
    "SecurityError",
    "SyntaxError",
    "TimeoutError",
    "TypeError",
    "Error",
];

const REASONS: [&str; 34] = [
    "cannot read properties of undefined",
    "cannot read properties of null",
    "undefined is not an object",
    "null is not an object",
    "is not a function",
    "is not defined",
    "is not iterable",
    "maximum call stack size exceeded",
    "maximum update depth exceeded",
    "rendered more hooks than",
    "rendered fewer hooks than",
    "minified react error",
    "removechild",
    "insertbefore",
    "failed to fetch dynamically imported module",
    "error loading dynamically imported module",
    "importing a module script failed",
    "failed to fetch",
    "load failed",
    "unexpected token",
    "unexpected end of json input",
    "is not valid json",
    "json parse error",
    "gateway is not connected",
    "gateway not connected",
    "websocket",
    "unsupported in embedded portal",
    "portal bridge",
    "timed out",
    "timeout",
    "aborted",
    "unauthorized",
    "forbidden",
    "method not found",
];

/// Channels a trace line may name (`identity-trace.ts`, `boot.ts`).
const CHANNELS: [&str; 5] = [
    "boot",
    "gateway-close",
    "gateway-route",
    "session-route",
    "profile-route",
];

struct Limiter {
    since: Option<Instant>,
    lines: u32,
    left_out: u32,
}

static LIMITER: Mutex<Limiter> = Mutex::new(Limiter {
    since: None,
    lines: 0,
    left_out: 0,
});

impl Limiter {
    /// Whether another line may be written, and how many were left out before it.
    fn admit(&mut self, now: Instant) -> Option<u32> {
        let old = |at: Instant| now.saturating_duration_since(at) >= WINDOW;
        if self.since.is_none_or(old) {
            (self.since, self.lines) = (Some(now), 0);
        }
        if self.lines >= MAX_LINES {
            self.left_out = self.left_out.saturating_add(1);
            return None;
        }
        self.lines += 1;
        Some(std::mem::take(&mut self.left_out))
    }
}

/// A short name such as `overlay` or `chat-surface`; anything else could be a value.
fn name(raw: &str) -> Option<&str> {
    let raw = raw.trim();
    let plain = |c: char| c.is_ascii_alphabetic() || matches!(c, '-' | '_' | '.');
    (!raw.is_empty() && raw.len() <= MAX_NAME_CHARS && raw.chars().all(plain)).then_some(raw)
}

/// `[4-5]xx` right after the word "HTTP" or "status".
fn http_status(lower: &str) -> Option<&str> {
    ["http ", "status ", "status code "]
        .iter()
        .find_map(|word| {
            let after = &lower[lower.find(word)? + word.len()..];
            let code = after.get(..3)?;
            let ends = !after[3..].starts_with(|c: char| c.is_ascii_digit());
            (ends && code.starts_with(['4', '5']) && code.bytes().all(|b| b.is_ascii_digit()))
                .then_some(code)
        })
}

/// Script places such as `index-3f.js:1:20` from a stack.
fn places(raw: &str) -> Vec<&str> {
    let spot = |rest: &'_ str| -> Option<usize> {
        let file = rest.find(".js:")?;
        let ok = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
        if file > MAX_NAME_CHARS || !rest[..file].bytes().all(ok) {
            return None;
        }
        let digits = |b: &u8| b.is_ascii_digit() || *b == b':';
        Some(file + 4 + rest[file + 4..].bytes().take_while(digits).count())
    };
    let after = raw.split("/assets/").skip(1);
    let found = after.filter_map(|rest| Some(rest[..spot(rest)?].trim_end_matches(':')));
    found.take(MAX_PLACES).collect()
}

/// What is known about a failure, without any of its own words.
fn reason(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let kind = ERRORS.iter().find(|kind| raw.contains(**kind));
    let what = REASONS.iter().find(|what| lower.contains(**what));
    let status = http_status(&lower).map(|code| format!("HTTP {code}"));
    let known: Vec<String> = [kind, what]
        .into_iter()
        .flatten()
        .map(|part| (*part).to_owned())
        .chain(status)
        .collect();
    let mut out = if known.is_empty() {
        app_log::WITHHELD_REASON.to_owned()
    } else {
        known.join(": ")
    };
    let places = places(raw);
    if !places.is_empty() {
        out.push_str(" at ");
        out.push_str(&places.join(" < "));
    }
    out
}

/// `[boot] first paint +12ms (30ms)` keeps its words and times only when it is just that.
fn boot(rest: &str) -> Option<String> {
    let (label, times) = rest.split_once('+')?;
    let words: Vec<&str> = label.split_whitespace().map(name).collect::<Option<_>>()?;
    let (step, total) = times.split_once("ms (")?;
    let total = total.strip_suffix("ms)")?;
    let time = |t: &str| t.len() <= 9 && t.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    (words.len() <= 4 && time(step) && time(total))
        .then(|| format!("[page boot] {} +{step}ms ({total}ms)", words.join(" ")))
}

/// `[gateway-route win=secondary] ...` is an informational trace, never an error.
/// Emits only fixed allowlisted tokens so no connection id, URL, or profile name leaks.
fn route(rest: &str) -> Option<String> {
    if rest.starts_with("published connection=") {
        let local = rest.starts_with("published connection=local");
        let suffix = if local && rest[26..].chars().next().is_none_or(char::is_whitespace) {
            " (local)"
        } else {
            ""
        };
        return Some(format!("[page gateway-route] published{suffix}"));
    }
    let via = rest
        .split_whitespace()
        .find_map(|f| f.strip_prefix("via="))
        .filter(|v| matches!(*v, "primary" | "secondary"))?;
    let active = rest.starts_with("active ");
    let shared = rest.split_whitespace().any(|f| f.starts_with("shown="));
    let head = if active { "active via" } else { "via" };
    let tail = if active && shared { " shared" } else { "" };
    Some(format!("[page gateway-route] {head} {via}{tail}"))
}

fn line(raw: &str) -> String {
    let head = raw.strip_prefix('[').and_then(|r| r.split_once(']'));
    let Some((tag, rest)) = head else {
        return format!("[page] {}", reason(raw));
    };
    let rest = rest.trim();
    if tag.starts_with("renderer error:") {
        return format!("[page error] {}", reason(rest));
    }
    let channel = tag.split_whitespace().next().unwrap_or("");
    let Some(channel) = CHANNELS.iter().find(|known| **known == channel) else {
        return format!("[page] {}", reason(rest));
    };
    if *channel == "boot"
        && let Some(line) = boot(rest)
    {
        return line;
    }
    if *channel == "gateway-route"
        && let Some(line) = route(rest)
    {
        return line;
    }
    let role = rest
        .split_whitespace()
        .find_map(|f| f.strip_prefix("role="));
    match role.and_then(name) {
        Some(role) => format!("[page {channel}] {role}: {}", reason(rest)),
        None => format!("[page {channel}] {}", reason(rest)),
    }
}

fn boundary(report: &Value) -> String {
    let text = |key: &str| report.get(key).and_then(Value::as_str).unwrap_or("");
    let place = name(text("boundary")).unwrap_or("unknown");
    let head = |key: &str| text(key).chars().take(MAX_READ_CHARS).collect::<String>();
    let (message, stack) = (head("message"), head("componentStack"));
    format!(
        "[page crash:{place}] {}",
        reason(&format!("{message}\n{stack}"))
    )
}

/// Writes a page's report to `dir`, at most [`MAX_LINES`] per minute.
fn write(
    dir: Option<&Path>,
    limiter: &Mutex<Limiter>,
    now: Instant,
    method: &str,
    arg: &Value,
) -> Value {
    let refused = |error: &str| json!({ "ok": false, "error": error });
    let line = match (method, arg) {
        ("logLine", Value::String(raw)) if !raw.trim().is_empty() => {
            line(&raw.chars().take(MAX_READ_CHARS).collect::<String>())
        }
        ("reportRendererError", Value::Object(_)) => boundary(arg),
        _ => return refused("invalid_request"),
    };
    let Some(dir) = dir else {
        return refused("unavailable");
    };
    let admitted = limiter.lock().ok().and_then(|mut l| l.admit(now));
    let Some(left_out) = admitted else {
        return refused("rate_limited");
    };
    if left_out > 0 {
        let _ = app_log::append_line_in(dir, &format!("[page] {left_out} more lines left out"));
    }
    match app_log::append_line_in(dir, &line) {
        Ok(_) => json!({ "ok": true }),
        Err(_) => refused("unavailable"),
    }
}

/// Answers `logLine` and `reportRendererError`.
pub(crate) fn handle(method: &str, args: &[Value]) -> Value {
    let dir = app_log::config_dir().filter(|_| !crate::live_bridge::os_denied());
    let arg = args.first().unwrap_or(&Value::Null);
    write(dir.as_deref(), &LIMITER, Instant::now(), method, arg)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const PRIVATE: [&str; 6] = [
        "AbCdEf0123456789AbCdEf",
        "hunter2",
        "Dear diary",
        "someone@example.com",
        "/private/taxes.pdf",
        "4242424242424242",
    ];

    fn logged(run: impl FnOnce(&Path, &Mutex<Limiter>)) -> String {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!("wings-page-log-{}-{n}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let limiter = Mutex::new(Limiter {
            since: None,
            lines: 0,
            left_out: 0,
        });
        run(&dir, &limiter);
        let text = std::fs::read_to_string(app_log::log_path_in(&dir)).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        text
    }

    #[test]
    fn a_page_error_is_logged_without_any_of_its_own_words() {
        let secrets = PRIVATE.join(" ");
        let stack = "at f (http://127.0.0.1:4000/assets/index-3fA.js:12:345)\n\
                     at g (http://127.0.0.1:4000/assets/vendor.js:1:2)";
        let line = format!(
            "[renderer error:main] {secrets}: TypeError: Cannot read properties of undefined \
             (reading '{secrets}') {{\"password\":\"hunter2\"}} HTTP 502\n{stack}"
        );
        let report = json!({
            "label": secrets, "boundary": "overlay", "componentStack": stack,
            "message": format!("Minified React error #300; {secrets}"),
        });
        let close = format!(
            "[gateway-close win=main] role=primary conn=x profile={secrets} \
             sessions=20261223_abc reason=\"timed out {secrets}\""
        );
        let text = logged(|dir, limiter| {
            let ok = json!({ "ok": true });
            let now = Instant::now();
            for (method, arg) in [
                ("logLine", json!(line)),
                ("reportRendererError", report),
                ("logLine", json!(close)),
                ("logLine", json!("[boot] gateway open +12ms (340ms)")),
                ("logLine", json!(format!("[boot] {secrets} +12ms (340ms)"))),
                ("logLine", json!(secrets)),
            ] {
                assert_eq!(write(Some(dir), limiter, now, method, &arg), ok);
            }
        });
        for private in PRIVATE {
            assert!(!text.contains(private), "{private} in {text}");
        }
        for word in secrets.split_whitespace() {
            assert!(!text.contains(word), "{word} in {text}");
        }
        let withheld = app_log::WITHHELD_REASON;
        for want in [
            "[page error] TypeError: cannot read properties of undefined: HTTP 502 \
             at index-3fA.js:12:345 < vendor.js:1:2",
            "[page crash:overlay] minified react error at index-3fA.js:12:345 < vendor.js:1:2",
            "[page gateway-close] primary: timed out",
            "[page boot] gateway open +12ms (340ms)",
            &format!("[page boot] {withheld}"),
            &format!("[page] {withheld}"),
        ] {
            assert!(text.contains(want), "{want} in {text}");
        }
    }

    #[test]
    fn a_page_that_fails_in_a_loop_cannot_fill_the_log() {
        let text = logged(|dir, limiter| {
            let now = Instant::now();
            let huge = json!("x".repeat(1 << 20));
            let say = |at| write(Some(dir), limiter, at, "logLine", &huge);
            for _ in 0..MAX_LINES {
                assert_eq!(say(now), json!({ "ok": true }));
            }
            for _ in 0..7 {
                assert_eq!(say(now), json!({ "ok": false, "error": "rate_limited" }));
            }
            assert_eq!(say(now + WINDOW), json!({ "ok": true }));
        });
        assert_eq!(text.lines().count(), MAX_LINES as usize + 2);
        assert!(text.contains("[page] 7 more lines left out"));
        assert!(text.lines().all(|l| l.len() < 200));
    }

    #[test]
    fn nothing_is_reported_as_logged_when_it_was_not() {
        let limiter = Mutex::new(Limiter {
            since: None,
            lines: 0,
            left_out: 0,
        });
        let now = Instant::now();
        // A file is no folder, on any system.
        let file = std::env::current_exe().expect("this program");
        for (dir, method, arg) in [
            (None, "logLine", json!("x")),
            (Some(file.as_path()), "logLine", json!("x")),
            (None, "logLine", json!(7)),
            (None, "reportRendererError", json!("x")),
        ] {
            let got = write(dir, &limiter, now, method, &arg);
            assert_eq!(got["ok"], false, "{method} {arg}");
        }
    }

    #[test]
    fn gateway_route_lines_emit_allowlisted_labels_without_private_data() {
        assert_eq!(
            line("[gateway-route win=main] published connection=local via=primary"),
            "[page gateway-route] published (local)"
        );
        assert_eq!(
            line("[gateway-route win=main] published connection=secret-corp-host.internal"),
            "[page gateway-route] published"
        );
        assert_eq!(
            line(
                "[gateway-route win=secondary] conn:secret-id::ops via=secondary primary=-/default"
            ),
            "[page gateway-route] via secondary"
        );
        assert_eq!(
            line("[gateway-route win=secondary] active conn:secret-id via=primary shown=abc"),
            "[page gateway-route] active via primary shared"
        );
        assert_eq!(
            line("[gateway-route win=secondary] unknown token https://private.example"),
            "[page gateway-route] reason not recorded"
        );
    }
}
