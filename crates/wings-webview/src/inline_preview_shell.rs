//! Pure HTML/JS shell builders and message validators for sandboxed inline
//! preview widgets (`::preview`) and consented URL embed frames.
//!
//! All builders here perform zero I/O and escape every interpolated value for
//! HTML attribute, inline `<script>`, or CSS contexts.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::embed::{escape_js_json, escape_js_string};
use crate::events::INLINE_PREVIEW_BRIDGE_HANDLER;

/// Minimum allowed inline preview frame height in logical pixels.
pub const INLINE_PREVIEW_MIN_HEIGHT: u32 = 120;
/// Maximum allowed inline preview frame height in logical pixels.
pub const INLINE_PREVIEW_MAX_HEIGHT: u32 = 1_200;
/// Default inline preview frame height before measurement in logical pixels.
pub const INLINE_PREVIEW_DEFAULT_HEIGHT: u32 = 280;
/// Maximum inline preview frame width in logical pixels.
pub const INLINE_PREVIEW_MAX_FRAME_WIDTH: u32 = 960;
/// Minimum height delta (in logical pixels) required to apply a resize report.
pub const INLINE_PREVIEW_RESIZE_TOLERANCE: u32 = 4;
/// Maximum accepted widget intent prompt length in UTF-16 code units.
pub const MAX_INTENT_LENGTH: usize = 500;
/// Minimum interval in milliseconds between accepted widget intents.
pub const INTENT_THROTTLE_MS: u64 = 1_000;
/// Client-side timeout in milliseconds before an unacknowledged intent resolves
/// as `undelivered`.
pub const INTENT_ACK_TIMEOUT_MS: u64 = 5_000;
/// Maximum JavaScript safe integer (`2^53 - 1`).
pub const MAX_JS_SAFE_INT: u64 = (1u64 << 53) - 1;

/// `postMessage` type emitted by [`measurement_script`].
pub const SIZE_MESSAGE_TYPE: &str = "hermes-inline-preview-size";
/// `postMessage` type emitted by [`intent_script`].
pub const INTENT_MESSAGE_TYPE: &str = "hermes-inline-preview-intent";
/// `postMessage` type dispatched back to the widget iframe with an [`IntentAck`].
pub const INTENT_ACK_MESSAGE_TYPE: &str = "hermes-inline-preview-intent-ack";

const ALLOWED_EMBED_SANDBOX_TOKENS: &[&str] =
    &["allow-scripts", "allow-same-origin", "allow-presentation"];
const OUTER_SHELL_CSP: &str = "object-src 'none'; base-uri 'none'; form-action 'none'";

/// Resolved theme CSS custom properties injected first into `::preview` widget
/// documents so widget-authored styles always win on specificity/order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InlinePreviewTheme {
    pub foreground: String,
    pub muted_foreground: String,
    pub accent: String,
    pub border: String,
    pub card: String,
    pub font_family: String,
    /// `"light"` or `"dark"`. Any other value normalizes to `"dark"`.
    pub color_scheme: String,
}

/// Provider origin permitted to send height-resize `postMessage` events from a
/// consented URL embed iframe to the trusted outer shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbedResizeOrigin {
    Twitter,
    Instagram,
}

impl EmbedResizeOrigin {
    /// Exact serialized origin checked against `MessageEvent.origin`.
    pub const fn origin(self) -> &'static str {
        match self {
            Self::Twitter => "https://platform.twitter.com",
            Self::Instagram => "https://www.instagram.com",
        }
    }
}

/// Validated specification for wrapping a single consented URL embed `<iframe>`
/// inside an outer `about:blank` shell loaded via `WebViewBackend::load_html`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbedFrameSpec {
    /// Validated `https://` embed URL (or `http://127.0.0.1:<port>/__wings/youtube/<id>`).
    pub embed_url: String,
    /// Accessible `title` attribute for the iframe.
    pub title: String,
    /// Optional `sandbox` attribute tokens (only `allow-scripts`,
    /// `allow-same-origin`, and `allow-presentation` are permitted).
    pub sandbox: Option<String>,
    /// Optional `allow` permissions policy attribute.
    pub allow: Option<String>,
    /// `"light"` or `"dark"`. Any other value normalizes to `"dark"`.
    pub color_scheme: String,
    /// Optional origin-checked resize protocol for the embedded provider.
    pub resize_origin: Option<EmbedResizeOrigin>,
    /// When `true`, emits `scrolling="no"` on the iframe.
    pub scrolling_no: bool,
    /// When `true`, emits the `allowfullscreen` attribute on the iframe.
    pub allow_fullscreen: bool,
    /// The hint over a map, which takes the wheel only while Cmd or Ctrl is held.
    pub scroll_gate: Option<String>,
}

/// Structured acknowledgment returned to `window.hermes.send(prompt)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntentAck {
    Ok,
    Invalid,
    TooLong { max_length: usize },
    Throttled { retry_after_ms: u64 },
    Undelivered,
}

impl IntentAck {
    /// Serializes this acknowledgment to the wire JSON contract expected by
    /// `window.hermes.send(prompt)`.
    pub fn to_json_value(&self) -> Value {
        match self {
            Self::Ok => json!({ "ok": true }),
            Self::Invalid => json!({ "ok": false, "error": "invalid" }),
            Self::TooLong { max_length } => json!({
                "ok": false,
                "error": "too_long",
                "maxLength": max_length,
            }),
            Self::Throttled { retry_after_ms } => json!({
                "ok": false,
                "error": "throttled",
                "retryAfterMs": retry_after_ms,
            }),
            Self::Undelivered => json!({ "ok": false, "error": "undelivered" }),
        }
    }
}

/// Clamps an optional initial widget `height` into
/// `[INLINE_PREVIEW_MIN_HEIGHT, INLINE_PREVIEW_MAX_HEIGHT]`.
pub fn clamp_frame_height(raw: u32) -> u32 {
    raw.clamp(INLINE_PREVIEW_MIN_HEIGHT, INLINE_PREVIEW_MAX_HEIGHT)
}

/// Validates a reported iframe height from a bridge message, clamping to
/// `[INLINE_PREVIEW_MIN_HEIGHT, INLINE_PREVIEW_MAX_HEIGHT]` and suppressing
/// jitter within [`INLINE_PREVIEW_RESIZE_TOLERANCE`] pixels of `current_height`.
pub fn frame_size_from_message(raw_height: f64, current_height: u32) -> Option<u32> {
    if !raw_height.is_finite() || raw_height <= 0.0 {
        return None;
    }
    let min = f64::from(INLINE_PREVIEW_MIN_HEIGHT);
    let max = f64::from(INLINE_PREVIEW_MAX_HEIGHT);
    let clamped = raw_height.round().clamp(min, max) as u32;
    (clamped.abs_diff(current_height) > INLINE_PREVIEW_RESIZE_TOLERANCE).then_some(clamped)
}

/// Validates an inbound `window.hermes.send(prompt)` payload and applies the
/// [`MAX_INTENT_LENGTH`] (UTF-16 code units, never truncated) and
/// [`INTENT_THROTTLE_MS`] rate limit.
pub fn evaluate_intent(
    raw_prompt: &str,
    last_accepted_at: Option<Instant>,
    now: Instant,
) -> Result<String, IntentAck> {
    let trimmed = raw_prompt.trim();
    if trimmed.is_empty() {
        return Err(IntentAck::Invalid);
    }
    if trimmed.encode_utf16().count() > MAX_INTENT_LENGTH {
        return Err(IntentAck::TooLong {
            max_length: MAX_INTENT_LENGTH,
        });
    }
    if let Some(prev) = last_accepted_at {
        let elapsed = now.saturating_duration_since(prev);
        let window = Duration::from_millis(INTENT_THROTTLE_MS);
        if elapsed < window {
            let rem_ms = window.saturating_sub(elapsed).as_millis();
            let retry_after_ms = u64::try_from(rem_ms).unwrap_or(INTENT_THROTTLE_MS).max(1);
            return Err(IntentAck::Throttled { retry_after_ms });
        }
    }
    Ok(trimmed.to_owned())
}

/// Escapes `raw` for safe placement inside a double-quoted HTML attribute
/// (including `<iframe srcdoc="...">`).
pub fn escape_html_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\0' => {}
            _ => out.push(ch),
        }
    }
    out
}

fn normalize_color_scheme(raw: &str) -> &'static str {
    if raw.trim().eq_ignore_ascii_case("light") {
        "light"
    } else {
        "dark"
    }
}

fn sanitize_css_value(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| {
            !c.is_control() && !matches!(c, '<' | '>' | ';' | '{' | '}' | '\u{2028}' | '\u{2029}')
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Builds the `<style>` theme prelude injected first into a `::preview`
/// document so widget CSS can override it cleanly.
pub fn theme_prelude(theme: &InlinePreviewTheme) -> String {
    let scheme = normalize_color_scheme(&theme.color_scheme);
    let fg = sanitize_css_value(&theme.foreground, "inherit");
    let muted = sanitize_css_value(&theme.muted_foreground, "inherit");
    let accent = sanitize_css_value(&theme.accent, "currentColor");
    let border = sanitize_css_value(&theme.border, "currentColor");
    let card = sanitize_css_value(&theme.card, "transparent");
    let font = sanitize_css_value(&theme.font_family, "sans-serif");
    format!(
        "<style data-hermes-theme-prelude>:root{{color-scheme:{scheme};\
         --foreground:{fg};--muted-foreground:{muted};--accent:{accent};\
         --border:{border};--card:{card};}}\
         html,body{{margin:0;padding:0;background:transparent;\
         color:var(--foreground,inherit);font-family:{font};}}</style>"
    )
}

/// Builds the raw JavaScript injected into the sandboxed widget `srcdoc` that
/// reports document height changes via `window.parent.postMessage`.
pub fn measurement_script(token: &str) -> String {
    let tok = escape_js_string(token);
    format!(
        r#"(function(){{"use strict";var T={tok};var last=0;function measure(){{var d=document.documentElement;var b=document.body;var h=Math.ceil(Math.max(d?d.scrollHeight:0,b?b.scrollHeight:0));if(!Number.isFinite(h)||h<=0)return;if(Math.abs(h-last)>1){{last=h;try{{window.parent.postMessage({{type:"{SIZE_MESSAGE_TYPE}",token:T,height:h}},"*");}}catch(_){{}}}}}}if(typeof ResizeObserver==="function"){{try{{var ro=new ResizeObserver(measure);if(document.documentElement)ro.observe(document.documentElement);if(document.body)ro.observe(document.body);}}catch(_){{}}}}window.addEventListener("load",measure);if(document.readyState==="loading"){{document.addEventListener("DOMContentLoaded",measure,{{once:true}});}}measure();}})();"#
    )
}

/// Builds the raw JavaScript injected into the sandboxed widget `srcdoc` that
/// exposes `window.hermes = { send, maxLength: 500 }` and captures clicks on
/// `[data-hermes-send]` elements.
pub fn intent_script(token: &str) -> String {
    let tok = escape_js_string(token);
    format!(
        r#"(function(){{"use strict";var T={tok};var MAX={MAX_INTENT_LENGTH};var TIMEOUT={INTENT_ACK_TIMEOUT_MS};var seq=0;var pending=new Map();function send(prompt){{return new Promise(function(resolve){{if(typeof prompt!=="string"){{resolve({{ok:false,error:"invalid"}});return;}}var trimmed=prompt.trim();if(trimmed.length===0){{resolve({{ok:false,error:"invalid"}});return;}}if(trimmed.length>MAX){{resolve({{ok:false,error:"too_long",maxLength:MAX}});return;}}seq+=1;var id=seq;var timer=setTimeout(function(){{if(pending.delete(id))resolve({{ok:false,error:"undelivered"}});}},TIMEOUT);pending.set(id,{{resolve:resolve,timer:timer}});try{{window.parent.postMessage({{type:"{INTENT_MESSAGE_TYPE}",token:T,id:id,prompt:prompt}},"*");}}catch(_){{if(pending.delete(id)){{clearTimeout(timer);resolve({{ok:false,error:"undelivered"}});}}}}}});}}window.addEventListener("message",function(ev){{if(ev.source!==window.parent)return;var d=ev.data;if(!d||typeof d!=="object"||d.type!=="{INTENT_ACK_MESSAGE_TYPE}"||d.token!==T)return;var entry=pending.get(d.id);if(!entry)return;pending.delete(d.id);clearTimeout(entry.timer);entry.resolve(d.ack&&typeof d.ack==="object"?d.ack:{{ok:false,error:"undelivered"}});}});document.addEventListener("click",function(ev){{var t=ev.target;var el=t&&typeof t.closest==="function"?t.closest("[data-hermes-send]"):null;if(!el)return;var text=el.getAttribute("data-hermes-send")||"";void send(text);}},true);var api=Object.freeze({{send:send,maxLength:MAX}});try{{Object.defineProperty(window,"hermes",{{value:api,writable:false,configurable:false,enumerable:true}});}}catch(_){{window.hermes=api;}}}})();"#
    )
}

pub(crate) fn host_post_fn_js() -> String {
    format!(
        r#"function postToHost(env){{try{{var wk=window.webkit&&window.webkit.messageHandlers&&window.webkit.messageHandlers.{INLINE_PREVIEW_BRIDGE_HANDLER};if(wk&&typeof wk.postMessage==="function"){{wk.postMessage(JSON.stringify(env));return true;}}var cw=window.chrome&&window.chrome.webview;if(cw&&typeof cw.postMessage==="function"){{cw.postMessage(Object.assign({{handler:"{INLINE_PREVIEW_BRIDGE_HANDLER}"}},env));return true;}}}}catch(_){{}}return false;}}"#
    )
}

/// Builds the raw outer-shell JavaScript for a `::preview` widget, bridging
/// validated `size` and `intent` messages from the sandboxed `<iframe id="w">`
/// to [`INLINE_PREVIEW_BRIDGE_HANDLER`] on macOS/Linux (`webkit.messageHandlers`)
/// and Windows (`chrome.webview.postMessage`).
pub fn widget_outer_shell_script(token: &str) -> String {
    let tok = escape_js_string(token);
    let post = host_post_fn_js();
    format!(
        r#"(function(){{"use strict";var T={tok};var frame=document.getElementById("w");{post}window.addEventListener("message",function(ev){{if(!frame||ev.source!==frame.contentWindow||ev.origin!=="null")return;var d=ev.data;if(!d||typeof d!=="object"||d.token!==T)return;if(d.type==="{SIZE_MESSAGE_TYPE}"){{if(typeof d.height==="number"&&Number.isFinite(d.height)&&d.height>0){{postToHost({{type:"size",token:T,height:d.height}});}}}}else if(d.type==="{INTENT_MESSAGE_TYPE}"){{if(typeof d.prompt!=="string")return;var id=typeof d.id==="number"&&Number.isSafeInteger(d.id)&&d.id>=0?d.id:null;postToHost({{type:"intent",token:T,id:id,prompt:d.prompt}});}}}});function deliverAck(msg){{if(!frame||!frame.contentWindow||!msg||typeof msg!=="object"||msg.token!==T)return;try{{frame.contentWindow.postMessage({{type:"{INTENT_ACK_MESSAGE_TYPE}",token:T,id:msg.id,ack:msg.ack}},"*");}}catch(_){{}}}}try{{Object.defineProperty(window,"__wingsInlinePreviewAck",{{value:deliverAck,writable:false,configurable:false,enumerable:false}});}}catch(_){{}}}})();"#
    )
}

/// Builds the JavaScript evaluated on the outer shell to deliver an
/// [`IntentAck`] back to the sandboxed widget iframe.
pub fn build_intent_ack_script(token: &str, id: u64, ack: &IntentAck) -> String {
    let payload = json!({
        "token": token,
        "id": id,
        "ack": ack.to_json_value(),
    });
    let encoded = escape_js_json(&payload).unwrap_or_else(|_| "null".to_owned());
    format!("window.__wingsInlinePreviewAck&&window.__wingsInlinePreviewAck({encoded});")
}

/// Builds the raw outer-shell JavaScript that listens for origin-checked height
/// resize `postMessage` events from a Twitter or Instagram embed iframe.
pub fn embed_outer_shell_script(token: &str, origin: EmbedResizeOrigin) -> String {
    let tok = escape_js_string(token);
    let expected = escape_js_string(origin.origin());
    let post = host_post_fn_js();
    let extract = match origin {
        EmbedResizeOrigin::Twitter => {
            r#"var te=d&&d["twttr.embed"];if(!te||typeof te!=="object"||te.method!=="twttr.private.resize"||!Array.isArray(te.params)||!te.params[0])return;var h=Number(te.params[0].height);"#
        }
        EmbedResizeOrigin::Instagram => {
            r#"if(!d||typeof d!=="object"||d.type!=="MEASURE"||!d.details||typeof d.details!=="object")return;var h=Number(d.details.height);"#
        }
    };
    format!(
        r#"(function(){{"use strict";var T={tok};var O={expected};var frame=document.getElementById("w");{post}window.addEventListener("message",function(ev){{if(!frame||ev.source!==frame.contentWindow||ev.origin!==O)return;var d=ev.data;if(typeof d==="string"){{try{{d=JSON.parse(d);}}catch(_){{return;}}}}{extract}if(Number.isFinite(h)&&h>0){{postToHost({{type:"size",token:T,height:h}});}}}});}})();"#
    )
}

/// Builds the outer trusted shell HTML document containing the single sandboxed
/// `<iframe id="w" sandbox="allow-scripts" srcdoc="…">` for a `::preview` widget.
pub fn build_inline_preview_shell_html(
    doc: &str,
    token: &str,
    theme: &InlinePreviewTheme,
) -> String {
    let clean_doc = if doc.contains('\0') {
        doc.replace('\0', "")
    } else {
        doc.to_owned()
    };
    let prelude = theme_prelude(theme);
    let with_prelude = inject_theme_prelude(&clean_doc, &prelude);
    let scripts = format!(
        "<script>{}</script><script>{}</script>",
        measurement_script(token),
        intent_script(token)
    );
    let framed_doc = inject_before_body_end(&with_prelude, &scripts);
    let escaped_srcdoc = escape_html_attr(&framed_doc);
    let outer_js = widget_outer_shell_script(token);
    let scheme = normalize_color_scheme(&theme.color_scheme);
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"{OUTER_SHELL_CSP}\">\
         <meta name=\"referrer\" content=\"no-referrer\">\
         <style>:root{{color-scheme:{scheme};}}html,body{{margin:0;padding:0;width:100%;height:100%;\
         overflow:hidden;background:transparent;}}</style></head>\
         <body><iframe id=\"w\" sandbox=\"allow-scripts\" referrerpolicy=\"no-referrer\" \
         style=\"border:0;width:100%;height:100%;background:transparent;display:block\" \
         title=\"Preview widget\" srcdoc=\"{escaped_srcdoc}\"></iframe>\
         <script>{outer_js}</script></body></html>\n"
    )
}

/// Validates `spec.embed_url` for use inside [`build_embed_shell_html`].
/// Permits `https://` URLs with a host and no userinfo, or `http://127.0.0.1:<port>/__wings/youtube/<id>`
/// loopback wrapper URLs.
pub fn validate_embed_iframe_url(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() || raw.trim() != raw || raw.chars().any(char::is_control) {
        return Err("embed url is empty, padded, or contains control characters");
    }
    let parsed = url::Url::parse(raw).map_err(|_| "embed url is malformed")?;
    if !parsed.has_host() || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("embed url must have a host and no userinfo");
    }
    match parsed.scheme() {
        "https" => Ok(parsed.into()),
        "http"
            if parsed.host_str() == Some("127.0.0.1")
                && parsed.port().is_some_and(|p| p != 0)
                && crate::embed::server::youtube_embed_page::parse_youtube_embed_id(
                    parsed.path(),
                )
                .is_some()
                && crate::embed::server::youtube_embed_page::parse_youtube_embed_query(
                    parsed.query(),
                )
                .is_some() =>
        {
            Ok(parsed.into())
        }
        _ => Err("embed url must use https or loopback youtube wrapper"),
    }
}

fn validate_sandbox_attr(raw: &str) -> Result<String, &'static str> {
    let mut out = Vec::new();
    for tok in raw.split_ascii_whitespace() {
        if !ALLOWED_EMBED_SANDBOX_TOKENS.contains(&tok) {
            return Err("disallowed iframe sandbox token");
        }
        if !out.contains(&tok) {
            out.push(tok);
        }
    }
    Ok(out.join(" "))
}

/// Lies over a map so that the wheel does not zoom it by accident, and says how to
/// (`embeds/scroll-gate.tsx`). The page often lacks the keyboard, so the pointer's own
/// modifiers count too.
const SCROLL_GATE_JS: &str = "(function(){\"use strict\";var g=document.getElementById(\"g\");\
    function set(on){g.style.pointerEvents=on?\"none\":\"auto\";}\
    function sync(e){set(e.metaKey||e.ctrlKey);}\
    function clear(){set(false);}\
    [\"keydown\",\"keyup\",\"mousemove\",\"wheel\"].forEach(function(k){\
    window.addEventListener(k,sync,{passive:true});});\
    window.addEventListener(\"blur\",clear);\
    document.documentElement.addEventListener(\"mouseleave\",clear);})();";
const SCROLL_GATE_CSS: &str = "#g{position:absolute;inset:0}\
    #g span{position:absolute;bottom:8px;left:8px;border-radius:6px;padding:2px 6px;\
    background:rgb(0 0 0/.55);color:white;font:500 10px/1.5 system-ui,sans-serif;\
    opacity:0;transition:opacity .15s}body:hover #g span{opacity:1}";

fn scroll_gate(hint: Option<&str>) -> String {
    hint.map_or_else(String::new, |hint| {
        let hint = escape_html_attr(hint);
        format!(
            "<style>{SCROLL_GATE_CSS}</style><div id=\"g\"><span>{hint}</span></div>\
             <script>{SCROLL_GATE_JS}</script>"
        )
    })
}

/// Builds the outer trusted shell HTML document containing a single consented
/// URL embed `<iframe>` with strict sandbox, `referrerpolicy`, and optional
/// origin-checked resize listener.
pub fn build_embed_shell_html(spec: &EmbedFrameSpec, token: &str) -> Result<String, &'static str> {
    let url = validate_embed_iframe_url(&spec.embed_url)?;
    let escaped_url = escape_html_attr(&url);
    let title = if spec.title.trim().is_empty() {
        "Embedded content"
    } else {
        spec.title.trim()
    };
    let escaped_title = escape_html_attr(title);
    let sandbox_attr = match spec.sandbox.as_deref() {
        Some(raw) => {
            let validated = validate_sandbox_attr(raw)?;
            format!(" sandbox=\"{validated}\"")
        }
        None => String::new(),
    };
    let allow_attr = match spec.allow.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            if raw
                .chars()
                .any(|c| c.is_control() || matches!(c, '<' | '>'))
            {
                return Err("embed allow attribute contains disallowed characters");
            }
            format!(" allow=\"{}\"", escape_html_attr(raw.trim()))
        }
        _ => String::new(),
    };
    let scrolling_attr = if spec.scrolling_no {
        " scrolling=\"no\""
    } else {
        ""
    };
    let fullscreen_attr = if spec.allow_fullscreen {
        " allowfullscreen"
    } else {
        ""
    };
    let scheme = normalize_color_scheme(&spec.color_scheme);
    let script_tag = match spec.resize_origin {
        Some(origin) => format!(
            "<script>{}</script>",
            embed_outer_shell_script(token, origin)
        ),
        None => String::new(),
    };
    let gate = scroll_gate(spec.scroll_gate.as_deref());
    Ok(format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"{OUTER_SHELL_CSP}\">\
         <style>:root{{color-scheme:{scheme};}}html,body{{margin:0;padding:0;width:100%;height:100%;\
         overflow:hidden;background:transparent;}}</style></head>\
         <body><iframe id=\"w\" src=\"{escaped_url}\" title=\"{escaped_title}\"{sandbox_attr}\
         {allow_attr}{scrolling_attr}{fullscreen_attr} \
         referrerpolicy=\"strict-origin-when-cross-origin\" \
         style=\"border:0;width:100%;height:100%;background:transparent;display:block;\
         color-scheme:{scheme};\"></iframe>{gate}{script_tag}</body></html>\n"
    ))
}

fn find_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    if needle_lower.is_empty() || needle_lower.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle_lower.len()).position(|w| {
        w.iter()
            .zip(needle_lower)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
    })
}

fn rfind_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    if needle_lower.is_empty() || needle_lower.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle_lower.len()).rposition(|w| {
        w.iter()
            .zip(needle_lower)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
    })
}

fn find_tag_close_after(html: &str, tag_lower: &[u8]) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut cursor = 0;
    while cursor < bytes.len() {
        let rel = find_ascii_ci(&bytes[cursor..], tag_lower)?;
        let start = cursor + rel;
        let after = start + tag_lower.len();
        let boundary = bytes
            .get(after)
            .is_some_and(|&b| b == b'>' || b == b'/' || b.is_ascii_whitespace());
        if boundary {
            let end_rel = bytes[after..].iter().position(|&b| b == b'>')?;
            return Some(after + end_rel + 1);
        }
        cursor = after;
    }
    None
}

fn inject_theme_prelude(doc: &str, prelude: &str) -> String {
    let insert_at = find_tag_close_after(doc, b"<head")
        .or_else(|| find_tag_close_after(doc, b"<html"))
        .or_else(|| find_tag_close_after(doc, b"<!doctype"))
        .unwrap_or(0);
    let mut out = String::with_capacity(doc.len() + prelude.len());
    out.push_str(&doc[..insert_at]);
    out.push_str(prelude);
    out.push_str(&doc[insert_at..]);
    out
}

fn inject_before_body_end(doc: &str, snippet: &str) -> String {
    let bytes = doc.as_bytes();
    let mut search_end = bytes.len();
    while let Some(pos) = rfind_ascii_ci(&bytes[..search_end], b"</body") {
        let after = pos + 6;
        if bytes
            .get(after)
            .is_some_and(|&b| b == b'>' || b.is_ascii_whitespace())
        {
            let mut out = String::with_capacity(doc.len() + snippet.len());
            out.push_str(&doc[..pos]);
            out.push_str(snippet);
            out.push_str(&doc[pos..]);
            return out;
        }
        search_end = pos;
    }
    let mut out = String::with_capacity(doc.len() + snippet.len());
    out.push_str(doc);
    out.push_str(snippet);
    out
}

/// Wire envelope parsed from `wingsInlinePreview` bridge messages.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum InboundInlineMessage {
    Size {
        token: String,
        height: f64,
    },
    Intent {
        token: String,
        #[serde(default)]
        id: Option<Value>,
        #[serde(default)]
        prompt: Option<Value>,
    },
    Media {
        token: String,
        report: crate::inline_preview_host::media_frame::MediaReport,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_map_takes_the_wheel_only_while_a_key_is_held() {
        let spec = |scroll_gate: Option<&str>| EmbedFrameSpec {
            embed_url: "https://www.openstreetmap.org/export/embed.html".into(),
            title: "Map".into(),
            sandbox: None,
            allow: None,
            color_scheme: "dark".into(),
            resize_origin: None,
            scrolling_no: false,
            allow_fullscreen: false,
            scroll_gate: scroll_gate.map(str::to_owned),
        };
        let html = build_embed_shell_html(&spec(Some("Hold <Ctrl>")), "t").expect("shell");
        let gate = html.find("<div id=\"g\">").expect("gate");
        assert!(
            html.find("</iframe>").expect("frame") < gate,
            "over the map"
        );
        assert!(html.contains("Hold &lt;Ctrl&gt;") && html.contains("metaKey||e.ctrlKey"));
        let plain = build_embed_shell_html(&spec(None), "t").expect("shell");
        assert!(!plain.contains("id=\"g\""));
    }
}
