//! Opt-in, unprivileged console capture for [`crate::PreviewWebViewHost`].
//!
//! Because macOS `WKWebView` and `WebKitGTK` 4.1 expose no public UI-process delegate
//! for guest `console.*` output (macOS exposes only private `_webView:didReceiveConsoleMessage:`
//! SPI), this module injects a small main-frame `AtDocumentStart` script that forwards
//! `console.{debug,log,info,warn,error}`, `error`, and `unhandledrejection` events over
//! a dedicated, unprivileged script-message handler ([`PREVIEW_CONSOLE_HANDLER`]).
//!
//! Untrusted-page bounds mirror Desktop's `preview-console-state.ts` (`584faaea`):
//! - 200 entries max, 64 KiB chars per message, 4 KiB chars per source URL, 512 KiB total.
//! - Payloads exceeding [`MAX_PREVIEW_CONSOLE_BRIDGE_BYTES`] or containing embedded NULs
//!   are dropped before parsing.
//! - Text is normalized to plain UTF-8 with C0 control characters (except `\n`/`\t`) and
//!   Unicode bidi override characters stripped, and truncated at UTF-8 char boundaries.
//! - The channel is strictly read-only into the console drawer; nothing reaches chat or
//!   the clipboard without an explicit user click.

use crate::events::WebViewInitOptions;

/// Dedicated unprivileged script-message handler for the in-app Browser console drawer.
pub const PREVIEW_CONSOLE_HANDLER: &str = "wingsPreviewConsole";

/// Hard UTF-8 byte cap for a single inbound console JSON payload.
pub const MAX_PREVIEW_CONSOLE_BRIDGE_BYTES: usize = 72 * 1024;

/// Maximum retained console entries (`PREVIEW_CONSOLE_MAX_ENTRIES` in Desktop).
pub const PREVIEW_CONSOLE_MAX_ENTRIES: usize = 200;

/// Maximum characters per console message (`PREVIEW_CONSOLE_MAX_MESSAGE_CHARS`).
pub const PREVIEW_CONSOLE_MAX_MESSAGE_CHARS: usize = 64 * 1024;

/// Maximum characters per console source URL (`PREVIEW_CONSOLE_MAX_SOURCE_CHARS`).
pub const PREVIEW_CONSOLE_MAX_SOURCE_CHARS: usize = 4 * 1024;

/// Maximum aggregate characters across retained entries (`PREVIEW_CONSOLE_MAX_TOTAL_CHARS`).
pub const PREVIEW_CONSOLE_MAX_TOTAL_CHARS: usize = 512 * 1024;

/// Suffix appended when a console message or source exceeds its character budget.
pub const PREVIEW_CONSOLE_TRUNCATION_MARKER: &str = "\n… [truncated]";

/// One sanitized, length-limited console event captured from a preview page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewConsoleMessage {
    /// Severity level matching Desktop/Electron (`0=log`, `1=info`, `2=warn`, `3=error`).
    pub level: u8,
    /// Plain, sanitized, length-limited message text.
    pub message: String,
    /// Optional plain, sanitized, length-limited source URL or filename.
    pub source: Option<String>,
    /// Optional 1-based line number reported by the error event.
    pub line: Option<u32>,
}

/// Main-frame `AtDocumentStart` script capturing guest `console.*` and uncaught errors.
///
/// Captures host/intrinsic helpers up front so page prototype mutations cannot throw or
/// redirect messages, never reads cookies/storage, rate-limits bursts to 200/250 ms before
/// touching arguments, and formats objects with a bounded, non-invoking walker (no
/// `JSON.stringify` on guest objects, no `toJSON`, no getter invocation where avoidable).
pub const CAPTURE_SCRIPT: &str = r#"(function () {
  "use strict";
  try {
    if (typeof window !== "object" || window === null || window !== window.top) return;
    var HANDLER = "wingsPreviewConsole";
    var MAX_MSG = 65536;
    var MAX_SRC = 4096;
    var MAX_ARGS = 32;
    var MAX_DEPTH = 4;
    var MAX_KEYS = 32;
    var MAX_ITEMS = 32;
    var MAX_NODES = 128;
    var MAX_STR = 1024;
    var BURST_LIMIT = 200;
    var BURST_MS = 250;
    var stringify = JSON.stringify;
    var toStr = String;
    var sliceStr = String.prototype.slice;
    var errorProto = Error.prototype;
    var dateProto = Date.prototype;
    var hasOwn = Object.prototype.hasOwnProperty;
    var getDesc = Object.getOwnPropertyDescriptor;
    var getProto = Object.getPrototypeOf;
    var defProp = Object.defineProperty;
    var createNull = Object.create;
    var isArray = Array.isArray;
    var arrPush = Array.prototype.push;
    var arrJoin = Array.prototype.join;
    var nowFn = Date.now;
    var dateIso = Date.prototype.toISOString;
    var symToStr = Symbol.prototype.toString;
    var fnApply = Function.prototype.apply;
    var mathFloor = Math.floor;
    var isFin = isFinite;
    var nonAsciiTest = RegExp.prototype.test.bind(/[^\x00-\x7f]/);
    var WeakSetCtor = WeakSet;
    var wsHas = WeakSet.prototype.has;
    var wsAdd = WeakSet.prototype.add;
    var wsDel = WeakSet.prototype.delete;
    var wkMh = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers[HANDLER];
    var wkPost = wkMh && typeof wkMh.postMessage === "function" ? wkMh.postMessage.bind(wkMh) : null;
    var wv = window.chrome && window.chrome.webview;
    var wvPost = !wkPost && wv && typeof wv.postMessage === "function" ? wv.postMessage.bind(wv) : null;
    if (!wkPost && !wvPost) return;
    var winStart = nowFn();
    var winCount = 0;
    function allowSend() {
      var t = nowFn();
      if (t - winStart >= BURST_MS) { winStart = t; winCount = 0; }
      if (winCount >= BURST_LIMIT) return false;
      winCount += 1;
      return true;
    }
    function clip(s, max) {
      return s.length > max ? sliceStr.call(s, 0, max) : s;
    }
    function push(st, s) {
      if (st.rem <= 0 || !s) return;
      var c = clip(s, st.rem);
      arrPush.call(st.out, c);
      st.rem -= c.length;
    }
    function accessorTag(d) {
      if (d.get && d.set) return "[Getter/Setter]";
      return d.get ? "[Getter]" : "[Setter]";
    }
    // Object#toString consults even inherited Symbol.toStringTag getters.
    function safeTag(v) {
      try {
        var proto = getProto(v);
        for (var i = 0; proto && i < 16; i += 1) {
          if (proto === errorProto) return "[object Error]";
          if (proto === dateProto) return "[object Date]";
          proto = getProto(proto);
        }
      } catch (_) {}
      return "[Object]";
    }
    // Capture the browser's event readers before the page runs. Never look up
    // a property on a dispatched event through a page-defined accessor.
    function eventReader(ctor, key) {
      var d = ctor && getDesc(ctor.prototype, key);
      var read = d && d.get;
      return function (ev) {
        if (read) {
          try { return read.call(ev); } catch (_) {}
        }
        var own = getDesc(ev, key);
        return own && hasOwn.call(own, "value") ? own.value : undefined;
      };
    }
    var errorMessage = eventReader(window.ErrorEvent, "message");
    var errorSource = eventReader(window.ErrorEvent, "filename");
    var errorLine = eventReader(window.ErrorEvent, "lineno");
    var rejectionReason = eventReader(window.PromiseRejectionEvent, "reason");
    function ownString(v, key, max) {
      var d = getDesc(v, key);
      if (!d || d.get || d.set || typeof d.value !== "string") return null;
      return clip(d.value, max);
    }
    function writeVal(v, depth, seen, st, quoted) {
      if (st.rem <= 0) return;
      if (v === null) { push(st, "null"); return; }
      if (v === undefined) { push(st, "undefined"); return; }
      var ty = typeof v;
      if (ty === "string") {
        if (!quoted) { push(st, clip(v, st.rem)); return; }
        var body = v.length > MAX_STR ? sliceStr.call(v, 0, MAX_STR) + "…" : v;
        push(st, stringify(body));
        return;
      }
      if (ty === "number" || ty === "boolean") { push(st, clip(toStr(v), 64)); return; }
      if (ty === "bigint") { push(st, clip(toStr(v), MAX_STR) + "n"); return; }
      if (ty === "symbol") { try { push(st, clip(symToStr.call(v), MAX_STR)); } catch (_) { push(st, "Symbol()"); } return; }
      if (ty === "function") { push(st, "[Function]"); return; }
      try {
        if (isArray(v)) {
          if (wsHas.call(seen, v)) { push(st, "[Circular]"); return; }
          if (depth >= MAX_DEPTH || st.nodes >= MAX_NODES) { push(st, "[Array]"); return; }
          var ld = getDesc(v, "length");
          var len = ld && !ld.get && typeof ld.value === "number" && ld.value >= 0 ? mathFloor(ld.value) : 0;
          st.nodes += 1;
          wsAdd.call(seen, v);
          push(st, "[");
          var limit = len < MAX_ITEMS ? len : MAX_ITEMS;
          for (var i = 0; i < limit && st.rem > 0; i += 1) {
            if (i > 0) push(st, ", ");
            var id = getDesc(v, toStr(i));
            if (!id) push(st, "<empty>");
            else if (id.get || id.set) push(st, accessorTag(id));
            else writeVal(id.value, depth + 1, seen, st, true);
          }
          if (len > MAX_ITEMS) push(st, ", … +" + (len - MAX_ITEMS) + " more");
          push(st, "]");
          wsDel.call(seen, v);
          return;
        }
        var tag = safeTag(v);
        if (tag === "[object Error]") {
          var ep = getProto(v);
          var en = ownString(v, "name", 128) || (ep && ownString(ep, "name", 128)) || "Error";
          var em = ownString(v, "message", st.rem);
          push(st, em !== null ? en + ": " + em : "[" + en + "]");
          return;
        }
        if (tag === "[object Date]") {
          try { push(st, dateIso.call(v)); } catch (_) { push(st, "[Invalid Date]"); }
          return;
        }
        if (wsHas.call(seen, v)) { push(st, "[Circular]"); return; }
        if (depth >= MAX_DEPTH || st.nodes >= MAX_NODES) { push(st, "[Object]"); return; }
        st.nodes += 1;
        wsAdd.call(seen, v);
        push(st, "{");
        var shown = 0;
        var more = false;
        for (var k in v) {
          if (!hasOwn.call(v, k)) continue;
          if (shown >= MAX_KEYS || st.rem <= 0) { more = true; break; }
          var kd = getDesc(v, k);
          if (!kd || !kd.enumerable) continue;
          if (shown > 0) push(st, ", ");
          push(st, stringify(clip(k, 128)) + ": ");
          if (kd.get || kd.set) push(st, accessorTag(kd));
          else writeVal(kd.value, depth + 1, seen, st, true);
          shown += 1;
        }
        if (more) push(st, ", …");
        push(st, "}");
        wsDel.call(seen, v);
      } catch (_) {
        push(st, safeTag(v));
      }
    }
    function fmtArgs(args, maxLen) {
      var st = createNull(null);
      st.out = [];
      st.rem = maxLen;
      st.nodes = 0;
      var seen = new WeakSetCtor();
      var n = args.length < MAX_ARGS ? args.length : MAX_ARGS;
      for (var j = 0; j < n && st.rem > 0; j += 1) {
        if (j > 0) push(st, " ");
        writeVal(args[j], 0, seen, st, false);
      }
      if (args.length > MAX_ARGS) push(st, " … +" + (args.length - MAX_ARGS) + " more");
      return arrJoin.call(st.out, "");
    }
    function tooWide(wire) {
      return wire.length > 68000 || (wire.length > 20000 && nonAsciiTest(wire));
    }
    function emitReady(level, message, source, line) {
      var payload = createNull(null);
      payload.level = level;
      payload.message = clip(toStr(message), MAX_MSG);
      if (typeof source === "string" && source.length > 0) payload.source = clip(source, MAX_SRC);
      if (typeof line === "number" && isFin(line) && line > 0) payload.line = mathFloor(line);
      try {
        var wire = stringify(payload);
        if (tooWide(wire)) {
          payload.message = clip(payload.message, 16384) + "\n… [truncated]";
          wire = stringify(payload);
        }
        if (tooWide(wire)) {
          payload.message = clip(payload.message, 4096) + "\n… [truncated]";
          wire = stringify(payload);
        }
        if (wkPost) {
          wkPost(wire);
        } else if (wvPost) {
          var obj = { handler: HANDLER, level: payload.level, message: payload.message };
          if (payload.source !== undefined) obj.source = payload.source;
          if (payload.line !== undefined) obj.line = payload.line;
          wvPost(obj);
        }
      } catch (_) {}
    }
    var con = window.console;
    if (con && typeof con === "object") {
      var methods = [["debug", 0], ["log", 0], ["info", 1], ["warn", 2], ["error", 3]];
      for (var i = 0; i < methods.length; i += 1) {
        (function (name, level) {
          var desc = getDesc(con, name);
          if (desc && (desc.get || desc.set)) return;
          if (desc && !desc.configurable && !desc.writable) return;
          var orig = desc ? desc.value : con[name];
          if (typeof orig !== "function") return;
          try {
            defProp(con, name, {
              configurable: true,
              writable: true,
              value: function () {
                if (allowSend()) {
                  try { emitReady(level, fmtArgs(arguments, MAX_MSG), "", 0); } catch (_) {}
                }
                return fnApply.call(orig, this, arguments);
              }
            });
          } catch (_) {}
        })(methods[i][0], methods[i][1]);
      }
    }
    window.addEventListener("error", function (ev) {
      try {
        if (!ev || !allowSend()) return;
        var msg = errorMessage(ev);
        emitReady(3, typeof msg === "string" && msg ? msg : "Uncaught error", errorSource(ev), errorLine(ev));
      } catch (_) {}
    }, true);
    window.addEventListener("unhandledrejection", function (ev) {
      try {
        if (!allowSend()) return;
        var reason = ev && "reason" in ev ? fmtArgs([rejectionReason(ev)], MAX_MSG) : "Unhandled promise rejection";
        emitReady(3, "Unhandled rejection: " + reason, "", 0);
      } catch (_) {}
    });
  } catch (_) {}
})();"#;

/// Returns unprivileged [`WebViewInitOptions`] enabling only [`PREVIEW_CONSOLE_HANDLER`].
pub fn init_options() -> WebViewInitOptions {
    WebViewInitOptions {
        user_scripts: vec![CAPTURE_SCRIPT.to_owned()],
        bridge_handlers: vec![PREVIEW_CONSOLE_HANDLER.to_owned()],
        ..WebViewInitOptions::default()
    }
}

/// Sanitizes untrusted text to plain UTF-8 and truncates it to `max_chars` Unicode scalar values.
pub fn sanitize_and_truncate(raw: &str, max_chars: usize) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(max_chars.saturating_mul(4)));
    let mut chars = raw.chars().peekable();
    let mut count = 0usize;
    let mut truncated = false;
    while let Some(ch) = chars.next() {
        let mapped = if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            '\n'
        } else if is_dropped_control(ch) {
            continue;
        } else {
            ch
        };
        if count == max_chars {
            truncated = true;
            break;
        }
        cleaned.push(mapped);
        count += 1;
    }
    if !truncated {
        return cleaned;
    }
    let marker = PREVIEW_CONSOLE_TRUNCATION_MARKER;
    let marker_chars = marker.chars().count();
    let keep = max_chars.saturating_sub(marker_chars);
    if let Some((byte_idx, _)) = cleaned.char_indices().nth(keep) {
        cleaned.truncate(byte_idx);
    } else if keep == 0 {
        cleaned.clear();
    }
    let take_marker = max_chars.min(marker_chars);
    for ch in marker.chars().take(take_marker) {
        cleaned.push(ch);
    }
    cleaned
}

const fn is_dropped_control(ch: char) -> bool {
    let c = ch as u32;
    (c < 0x20 && ch != '\n' && ch != '\t')
        || c == 0x7F
        || matches!(c, 0x061C | 0x200E..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069)
}

/// Validates and parses one inbound JSON payload from [`PREVIEW_CONSOLE_HANDLER`].
pub fn parse_payload(raw: &str) -> Option<PreviewConsoleMessage> {
    if raw.is_empty() || raw.len() > MAX_PREVIEW_CONSOLE_BRIDGE_BYTES || raw.contains('\0') {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    let obj = val.as_object()?;
    let level = obj
        .get("level")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0)
        .min(3) as u8;
    let raw_msg = obj.get("message")?.as_str()?;
    let message = sanitize_and_truncate(raw_msg, PREVIEW_CONSOLE_MAX_MESSAGE_CHARS);
    let source = obj
        .get("source")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_and_truncate(s, PREVIEW_CONSOLE_MAX_SOURCE_CHARS))
        .filter(|s| !s.is_empty());
    let line = obj
        .get("line")
        .and_then(serde_json::Value::as_u64)
        .filter(|&n| n > 0)
        .and_then(|n| u32::try_from(n).ok());
    Some(PreviewConsoleMessage {
        level,
        message,
        source,
        line,
    })
}

/// Returns [`init_options`] when `enabled`, else [`WebViewInitOptions::default`].
pub(crate) fn options_for(enabled: bool) -> WebViewInitOptions {
    if enabled {
        init_options()
    } else {
        WebViewInitOptions::default()
    }
}

/// Per-host opt-in console capture and inspectability flags (both default `false`).
#[derive(Default)]
pub(crate) struct HostConsoleFlags {
    pub(crate) capture: bool,
    pub(crate) inspectable: bool,
}

impl crate::preview_host::PreviewWebViewHost {
    /// Enables or disables opt-in unprivileged console capture (`wingsPreviewConsole`).
    ///
    /// Default is `false`, so callers such as [`Self::new`] keep completely empty
    /// [`WebViewInitOptions`].
    pub fn with_console_capture(mut self, enabled: bool) -> Self {
        self.console.capture = enabled;
        self
    }

    /// Returns whether toggling inspectability can programmatically open the inspector window.
    ///
    /// Currently `false` on all targets: macOS `WKWebView` exposes no public API to open the
    /// Web Inspector window, and the Linux `WebKitGTK` and Windows `WebView2` backends only
    /// toggle the enable flag via [`Self::set_inspectable`].
    pub const fn can_open_devtools_window() -> bool {
        false
    }

    /// Returns whether native Web Inspector / DevTools is currently enabled on the live host.
    ///
    /// Always `false` when closed and reset to `false` whenever a new page host is created.
    pub fn is_inspectable(&self) -> bool {
        self.is_open() && self.console.inspectable
    }

    /// Enables or disables native Web Inspector / DevTools via public backend API
    /// (`WKWebView.setInspectable:`, `webkit_settings_set_enable_developer_extras`,
    /// `ICoreWebView2Settings::SetAreDevToolsEnabled`).
    pub fn set_inspectable(&mut self, on: bool) {
        if let Some(backend) = self.backend_mut() {
            backend.set_inspectable(on);
            self.console.inspectable = on;
        }
    }
}

/// Maps a bridge message when it belongs to an enabled [`PREVIEW_CONSOLE_HANDLER`].
pub(crate) fn map_bridge(
    enabled: bool,
    handler: &str,
    payload: &str,
) -> Option<PreviewConsoleMessage> {
    (enabled && handler == PREVIEW_CONSOLE_HANDLER)
        .then(|| parse_payload(payload))
        .flatten()
}

/// Opens a preview backend using `new_web_view_with_options` only when options are non-empty.
pub(crate) fn open_backend(
    config: &crate::events::WebViewConfig,
    options: &WebViewInitOptions,
    host: crate::backend::BrowserHost,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> Result<crate::host::BuiltWebView, crate::host::WebViewError> {
    let res = if options.user_scripts.is_empty() && options.bridge_handlers.is_empty() {
        crate::backend::new_web_view(config, host, window, cx)
    } else {
        crate::backend::new_web_view_with_options(config, options, host, window, cx)
    };
    res.map_err(crate::host::WebViewError::CreateFailed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_payload_rejects_oversize_nul_and_malformed() {
        assert!(parse_payload("").is_none());
        assert!(parse_payload("{").is_none());
        assert!(parse_payload("[]").is_none());
        assert!(parse_payload(r#"{"level":1}"#).is_none());
        assert!(parse_payload("{\"message\":\"a\0b\"}").is_none());
        let huge = format!(
            r#"{{"message":"{}"}}"#,
            "x".repeat(MAX_PREVIEW_CONSOLE_BRIDGE_BYTES)
        );
        assert!(parse_payload(&huge).is_none());
    }

    #[test]
    fn parse_payload_sanitizes_controls_bidi_and_truncates() {
        let raw = r#"{"level":99,"message":"hi\r\n\u001b[31mred\u202eevil","source":" https://example.com/a.js ","line":42}"#;
        let msg = parse_payload(raw).expect("parsed");
        assert_eq!(msg.level, 3);
        assert_eq!(msg.message, "hi\n[31mredevil");
        assert_eq!(msg.source.as_deref(), Some("https://example.com/a.js"));
        assert_eq!(msg.line, Some(42));

        let long = "é".repeat(100);
        let cut = sanitize_and_truncate(&long, 30);
        assert_eq!(cut.chars().count(), 30);
        assert!(cut.ends_with(PREVIEW_CONSOLE_TRUNCATION_MARKER));
    }

    #[test]
    fn init_options_contains_only_console_handler() {
        let opts = init_options();
        assert!(opts.partition.is_none());
        assert!(!opts.ephemeral);
        assert_eq!(opts.bridge_handlers, vec![PREVIEW_CONSOLE_HANDLER]);
        assert_eq!(opts.user_scripts.len(), 1);
    }

    #[test]
    fn preview_host_console_capture_and_set_inspectable() {
        use std::cell::RefCell;
        use std::rc::Rc;

        use crate::preview_host::{PreviewPaneEvent, PreviewWebViewHost};
        use crate::recording::RecordingWebView;

        let rec_slot: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
        let r = Rc::clone(&rec_slot);
        let mut host = PreviewWebViewHost::new().with_console_capture(true);
        host.open_with("https://example.com/page", |cfg, opts, bhost| {
            assert_eq!(opts.bridge_handlers, vec![PREVIEW_CONSOLE_HANDLER]);
            assert_eq!(opts.user_scripts.len(), 1);
            assert!(opts.partition.is_none());
            let rec = RecordingWebView::with_options(cfg, opts, bhost);
            *r.borrow_mut() = Some(rec.clone());
            Ok((Box::new(rec), None))
        })
        .expect("opened");
        let rec = rec_slot.borrow().clone().unwrap();
        assert!(!rec.inspectable());
        host.set_inspectable(true);
        assert!(rec.inspectable());
        host.set_inspectable(false);
        assert!(!rec.inspectable());

        rec.emit_bridge_message(
            PREVIEW_CONSOLE_HANDLER,
            r#"{"level":2,"message":"warn msg","source":"https://example.com/a.js","line":7}"#,
        );
        // Unregistered/privileged handler names are never mapped to console events.
        rec.emit_bridge_message("wingsBridge", r#"{"level":0,"message":"spoof"}"#);
        let events = host.drain_events();
        assert!(events.iter().any(|e| {
            matches!(
                e,
                PreviewPaneEvent::ConsoleMessage(m)
                    if m.level == 2
                        && m.message == "warn msg"
                        && m.source.as_deref() == Some("https://example.com/a.js")
                        && m.line == Some(7)
            )
        }));
        assert!(
            !events.iter().any(|e| {
                matches!(e, PreviewPaneEvent::ConsoleMessage(m) if m.message == "spoof")
            })
        );
        host.set_inspectable(true);
        assert!(host.is_inspectable());
        assert!(rec.inspectable());
        host.close();
        assert!(!host.is_inspectable());
        host.set_inspectable(true);
        assert!(!host.is_inspectable());
    }

    #[test]
    fn capture_script_is_bounded_and_skips_getters_and_tojson() {
        assert!(!CAPTURE_SCRIPT.contains("stringify(v,"));
        let allow_pos = CAPTURE_SCRIPT.find("if (allowSend())").expect("allowSend");
        let fmt_pos = CAPTURE_SCRIPT.find("fmtArgs(arguments").expect("fmtArgs");
        assert!(allow_pos < fmt_pos, "burst gate must run before formatting");
        let Some(node) = [
            "/usr/bin/node",
            "/opt/homebrew/bin/node",
            "/usr/local/bin/node",
        ]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file()) else {
            return;
        };
        let harness = r#"
const vm = require('vm');
const script = process.env.WINGS_SCRIPT;
let now = 1000, getters = 0, toJson = 0, errGet = 0, tagGet = 0, protoToJson = 0;
const sent = [];
const box = {
  console: {
    log() { return 'RET'; },
    error() { throw new Error('boom'); },
  },
  JSON, String, Object, Array, Symbol, Date: Object.assign(function(...a){ return new Date(...a); }, { now: () => now, prototype: Date.prototype }),
  WeakSet, Math, isFinite, RegExp, Function, Error, TypeError,
  webkit: { messageHandlers: { wingsPreviewConsole: { postMessage: s => sent.push(s) } } },
  addEventListener(name, handler) { this[name] = handler; },
};
box.window = box; box.top = box;
vm.runInNewContext(script, box);
box.Object.prototype.toJSON = function() { protoToJson++; return 'pwn'; };
box.JSON = { stringify() { throw new Error('hijack'); } };
const a = { ok: 1, toJSON() { toJson++; return 0; } };
const b = { get x() { getters++; return 1; } };
Object.defineProperty(b, Symbol.toStringTag, { get() { tagGet++; return 'X'; } });
const e = new Error('m');
Object.defineProperty(e, 'message', { enumerable: true, get() { errGet++; return 'g'; } });
if (box.console.log(a, b, e, new TypeError('bad')) !== 'RET') process.exit(2);
const inherited = Object.create(b);
box.console.log(inherited);
box.error({ get message() { getters++; return 'computed'; } });
box.unhandledrejection({ get reason() { getters++; return 'computed'; } });
if (tagGet || getters) throw new Error(`computed tags: ${tagGet}; event reads: ${getters}`);
box.error({ message: 'example', filename: 'test.js', lineno: 42 });
const msg = JSON.parse(sent.at(-1));
if (msg.message !== 'example' || msg.source !== 'test.js' || msg.line !== 42) process.exit(7);
box.unhandledrejection({ reason: new Error('test') });
if (!JSON.parse(sent.at(-1)).message.includes('Error: test')) process.exit(8);
let caught = '';
try { box.console.error('e'); } catch (x) { caught = x.message; }
if (caught !== 'boom') process.exit(3);
box.console.log = () => 'CUSTOM';
if (box.console.log('after') !== 'CUSTOM') process.exit(4);
if (getters || toJson || errGet || tagGet || protoToJson) process.exit(5);
const m = JSON.parse(sent[0]).message;
if (!m.includes('[Getter]') || !m.includes('TypeError: bad') || m.includes('pwn')) process.exit(6);
"#;
        let out = std::process::Command::new(node)
            .args(["-e", harness])
            .env("WINGS_SCRIPT", CAPTURE_SCRIPT)
            .output()
            .expect("run node");
        assert!(
            out.status.success(),
            "node probe failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
