// ---------------------------------------------------------------------------
// Permissions
// ---------------------------------------------------------------------------

/// Deny by default; allow only fullscreen and sanitized clipboard writes.
/// Names follow Hermes Desktop's permission strings.
/// Desktop: `ALLOWED_PREVIEW_PERMISSIONS` / `isPreviewGuestPermissionAllowed`,
/// Hermes Desktop (`preview-guest-permissions.ts:16-20`).
pub fn is_permission_allowed(permission: &str) -> bool {
    matches!(
        permission,
        "fullscreen" | "automatic-fullscreen" | "clipboard-sanitized-write"
    )
}

/// Allow permissions for our own pinned Portal main-frame pages.
/// Allows microphone (`audioCapture`) only — never camera (`videoCapture`) or
/// ambiguous `media` — because `tools/mac-build/bundle.sh` declares only
/// `NSMicrophoneUsageDescription` (not `NSCameraUsageDescription`) and every
/// `getUserMedia` call in Desktop pin `584faaea` requests audio only.
pub fn is_portal_permission_allowed(permission: &str) -> bool {
    matches!(
        permission,
        "fullscreen" | "automatic-fullscreen" | "clipboard-sanitized-write" | "audioCapture"
    )
}

/// Shared view-level permission decision used across backends and `RecordingWebView`.
/// Only a non-inline-preview Portal view whose requesting main frame matches the pinned
/// loopback Portal origin receives [`is_portal_permission_allowed`]; every untrusted preview,
/// subframe, or unpinned origin uses [`is_permission_allowed`] (or deny-all for inline previews).
pub fn is_permission_allowed_for_view(
    is_portal: bool,
    is_inline_preview: bool,
    portal_origin_matches: bool,
    permission: &str,
) -> bool {
    if is_inline_preview {
        false
    } else if is_portal && portal_origin_matches {
        is_portal_permission_allowed(permission)
    } else {
        is_permission_allowed(permission)
    }
}

/// For sessions whose pages never need a permission.
/// Desktop: `denyAllPermissions`, Hermes Desktop (`session-permission-policy.ts:43`).
pub fn deny_all_permissions(_permission: &str) -> bool {
    false
}

/// Allow exactly the listed permissions. Desktop: `allowOnlyPermissions`,
/// Hermes Desktop (`session-permission-policy.ts:46-50`).
pub fn allow_only_permissions(permissions: &[&str]) -> impl Fn(&str) -> bool + use<> {
    let allowed: Vec<String> = permissions.iter().map(|p| p.to_string()).collect();
    move |permission| allowed.iter().any(|a| a == permission)
}

/// One predicate answering both permission paths, like Desktop's
/// `installSessionPermissionPolicy` (Hermes Desktop (`session-permission-policy.ts:29-40`)):
/// the request path (WebKit's media-capture delegate, which prompts) and the
/// check path (`navigator.permissions.query`, answered by
/// [`permission_deny_script`]).
pub struct PermissionPolicy<F: Fn(&str) -> bool> {
    predicate: F,
}

impl<F: Fn(&str) -> bool> PermissionPolicy<F> {
    pub fn new(predicate: F) -> Self {
        Self { predicate }
    }
    pub fn request(&self, permission: &str) -> bool {
        (self.predicate)(permission)
    }
    pub fn check(&self, permission: &str) -> bool {
        (self.predicate)(permission)
    }
}

/// The preview policy installed on every untrusted web view.
/// Desktop: `installPreviewGuestPermissionPolicy`, Hermes Desktop (`preview-guest-permissions.ts:23-25`).
pub fn preview_permission_policy() -> PermissionPolicy<fn(&str) -> bool> {
    PermissionPolicy::new(is_permission_allowed as fn(&str) -> bool)
}

/// The permission policy for our own pinned Portal main-frame pages.
pub fn portal_permission_policy() -> PermissionPolicy<fn(&str) -> bool> {
    PermissionPolicy::new(is_portal_permission_allowed as fn(&str) -> bool)
}

/// Web permission names a page can query or request, with the Hermes Desktop
/// permission each maps to (Hermes Desktop's permission type names).
pub const WEB_PERMISSIONS: [(&str, &str); 9] = [
    ("geolocation", "geolocation"),
    ("notifications", "notifications"),
    ("camera", "videoCapture"),
    ("microphone", "audioCapture"),
    ("display-capture", "display-capture"),
    ("clipboard-read", "clipboard-read"),
    ("clipboard-write", "clipboard-sanitized-write"),
    ("midi", "midiSysex"),
    ("pointer-lock", "pointerLock"),
];

fn denied_web_permissions_for<F: Fn(&str) -> bool>(
    policy: &PermissionPolicy<F>,
) -> Vec<&'static str> {
    WEB_PERMISSIONS
        .iter()
        .filter(|(_, desktop)| !policy.check(desktop))
        .map(|(web, _)| *web)
        .collect()
}

/// Web permission names the preview policy refuses.
pub fn denied_web_permissions() -> Vec<&'static str> {
    denied_web_permissions_for(&preview_permission_policy())
}

/// Web permission names the Portal main-frame policy refuses (microphone remains allowed
/// to reach the OS TCC gate; camera, geolocation, notifications, display-capture,
/// clipboard-read, midi, and pointer-lock stay denied).
pub fn portal_denied_web_permissions() -> Vec<&'static str> {
    denied_web_permissions_for(&portal_permission_policy())
}

/// Page-world script, injected at document start in every frame of untrusted previews.
/// Desktop rule: Hermes Desktop (`preview-guest-permissions.ts:5-20`).
pub fn permission_deny_script() -> String {
    build_permission_deny_script(&denied_web_permissions())
}

/// Main-frame page-world script for pinned Portal views; inject before the all-frames
/// [`permission_deny_script`] so subframes still receive the strict preview deny list.
pub fn portal_permission_deny_script() -> String {
    build_permission_deny_script(&portal_denied_web_permissions())
}

fn build_permission_deny_script(denied: &[&str]) -> String {
    let names = denied
        .iter()
        .map(|n| format!("'{n}':1"))
        .collect::<Vec<_>>()
        .join(",");
    let deny = |name: &str| denied.contains(&name);
    let mut s = String::from(
        "(function(){if(window.__hermesPermissionPolicy)return;window.__hermesPermissionPolicy=true;\n\
         var refuse=function(){return Promise.reject(new DOMException('Permission denied by Hermes','NotAllowedError'))};\n",
    );
    s.push_str(&format!(
        "var denied=Object.assign(Object.create(null),{{{names}}});try{{if(window.Permissions&&Permissions.prototype.query){{var q=Permissions.prototype.query;\
         Permissions.prototype.query=function(d){{var n=d&&d.name;if(denied[n]===1){{return Promise.resolve({{name:n,state:'denied',onchange:null,\
         addEventListener:function(){{}},removeEventListener:function(){{}}}})}}return q.apply(this,arguments)}};}}}}catch(_){{}}\n"
    ));
    if deny("geolocation") {
        s.push_str(
            "try{if(window.Geolocation){var g=Geolocation.prototype;var err=function(e){if(typeof e==='function'){setTimeout(function(){e({code:1,message:'User denied Geolocation',PERMISSION_DENIED:1,POSITION_UNAVAILABLE:2,TIMEOUT:3})},0)}};\n\
             g.getCurrentPosition=function(s,e){err(e)};g.watchPosition=function(s,e){err(e);return 0};}}catch(_){}\n",
        );
    }
    if deny("clipboard-read") {
        s.push_str("try{if(window.Clipboard){Clipboard.prototype.read=refuse;Clipboard.prototype.readText=refuse;}}catch(_){}\n");
    }
    if deny("display-capture") {
        s.push_str("try{if(window.MediaDevices&&MediaDevices.prototype.getDisplayMedia){MediaDevices.prototype.getDisplayMedia=refuse;}}catch(_){}\n");
    }
    let (deny_cam, deny_mic) = (deny("camera"), deny("microphone"));
    if deny_cam || deny_mic {
        let (dc, dm) = (i32::from(deny_cam), i32::from(deny_mic));
        s.push_str(&format!(
            "try{{if(window.MediaDevices){{var mp=MediaDevices.prototype;\
             if(mp.getUserMedia){{var gm=mp.getUserMedia;mp.getUserMedia=function(c){{\
             if(({dc}&&c&&c.video)||({dm}&&c&&c.audio))return refuse();return gm.apply(this,arguments)}};}}\
             if(mp.enumerateDevices){{var ed=mp.enumerateDevices;mp.enumerateDevices=function(){{\
             return Promise.resolve(ed.apply(this,arguments)).then(function(l){{\
             return Array.isArray(l)?l.filter(function(d){{var k=d&&d.kind;return !((({dc}&&k==='videoinput'))||(({dm}&&k==='audioinput')));}}):l;}});}};}}\
             }}}}catch(_){{}}\n"
        ));
    }
    if deny("notifications") {
        s.push_str(
            "try{if(window.Notification){Object.defineProperty(Notification,'permission',{get:function(){return 'denied'}});\
             Notification.requestPermission=function(cb){if(typeof cb==='function')cb('denied');return Promise.resolve('denied')};}}catch(_){}\n",
        );
    }
    s.push_str("})();");
    s
}

/// Stubs `window.print`: the native print panel crashed Desktop, so printing
/// is a no-op in the preview. Desktop: `PREVIEW_PRINT_GUARD_SCRIPT`,
/// `src/app/chat/right-rail/preview-pane.tsx:250-262`.
pub const PRINT_GUARD_SCRIPT: &str = "(function(){if(window.__hermesPrintGuard)return;window.__hermesPrintGuard=true;window.print=function(){console.warn(\"[Hermes] Printing is disabled in the in-app preview. Open the page in your browser to print.\");};})()";

/// Subframe-only print guard for Portal views: our own main-frame pages keep
/// `window.print()` (matching Desktop, which guards only preview guests), while
/// embedded subframes stay blocked.
pub const PORTAL_SUBFRAME_PRINT_GUARD_SCRIPT: &str = "(function(){if(window===window.top)return;if(window.__hermesPrintGuard)return;window.__hermesPrintGuard=true;window.print=function(){console.warn(\"[Hermes] Printing is disabled in the in-app preview. Open the page in your browser to print.\");};})()";

// ---------------------------------------------------------------------------
// Popups, window.open and `_blank` links
// ---------------------------------------------------------------------------

/// Desktop: `WindowOpenDecision`, Hermes Desktop (`window-open-policy.ts:23-25`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowOpenDecision {
    Deny,
}

/// Every popup / `window.open` request is denied and opens nothing
/// (GHSA-9f4c-93c8-jc8g). `on_denied` only logs the sanitized origin; a
/// panicking observer cannot change the decision.
/// Desktop: `createWindowOpenHandler`, Hermes Desktop (`window-open-policy.ts:46-58`).
pub fn window_open_decision(url: &str, on_denied: Option<&dyn Fn(&str)>) -> WindowOpenDecision {
    if let Some(observer) = on_denied {
        let origin = describe_denied_url(url);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| observer(&origin)));
    }
    WindowOpenDecision::Deny
}

/// Origin only, never the full URL (tokens stay out of logs).
/// Desktop: `describeDeniedUrl`, Hermes Desktop (`window-open-policy.ts:31-39`).
pub fn describe_denied_url(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(u) => {
            let origin = u.origin().ascii_serialization();
            if origin == "null" {
                format!("{}:", u.scheme())
            } else {
                origin
            }
        }
        Err(_) => "<unparseable>".into(),
    }
}

/// What the guest's click target is, as the preload sees it.
#[derive(Clone, Copy, Debug)]
pub enum GuestTarget<'a> {
    /// `event.target` is null.
    None,
    /// The target has no `closest` (not an element).
    NotElement,
    /// An element; `blank_anchor_href` is the enclosing `a[target="_blank"]`'s
    /// resolved `href`, if any.
    Element { blank_anchor_href: Option<&'a str> },
}

/// A click the guest saw. Desktop: `GuestClickEvent`, Hermes Desktop (`preview-guest-preload.ts:13-17`).
#[derive(Clone, Copy, Debug)]
pub struct GuestClick<'a> {
    pub button: Option<i64>,
    pub is_trusted: Option<bool>,
    pub target: GuestTarget<'a>,
}

/// The href the guest forwards to the host: only a trusted primary-button
/// click inside a `_blank` anchor qualifies (page script can dispatch a click
/// but cannot forge `isTrusted`). Desktop: `installGuestExternalHandoff`,
/// Hermes Desktop (`preview-guest-preload.ts:35-66`).
pub fn guest_external_handoff<'a>(click: &GuestClick<'a>) -> Option<&'a str> {
    if click.is_trusted != Some(true) || click.button.unwrap_or(0) != 0 {
        return None;
    }
    let GuestTarget::Element { blank_anchor_href } = click.target else {
        return None;
    };
    blank_anchor_href.filter(|href| !href.is_empty())
}

fn parse_http_url(raw: &str) -> Option<(&str, url::Url)> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    let has_prefix = trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
        || trimmed
            .as_bytes()
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"https://"));
    if !has_prefix {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    (matches!(parsed.scheme(), "http" | "https") && parsed.has_host()).then_some((trimmed, parsed))
}

/// Whether a URL a guest page handed up may open in the OS browser: http(s) only,
/// with an explicit `//` authority, a host, and no control characters (matching
/// `backend::validate_external_url`).
/// Desktop: `admitPreviewExternalUrl`, `src/lib/preview-external.ts:12-26`.
pub fn admit_external_url(raw: &str) -> bool {
    parse_http_url(raw).is_some()
}

/// The URL to hand the OS browser for a guest click, or `None`: the preload
/// rule, then host admission. Desktop: preload above plus
/// `src/app/chat/right-rail/preview-pane.tsx:1126-1146`.
pub fn blank_link_external_target(click: &GuestClick) -> Option<String> {
    let href = guest_external_handoff(click)?;
    admit_external_url(href).then(|| href.trim().to_string())
}

/// The handoff script is injected into the main frame only: Desktop's guest
/// preload runs in the main frame only (no `nodeIntegrationInSubFrames`
/// anywhere under `desktop main-process ` or `src/`), so a click inside a subframe is
/// never handed to the OS browser.
pub const HANDOFF_MAIN_FRAME_ONLY: bool = true;

/// Web Inspector starts off for every web view; only Desktop's explicit
/// "Open preview DevTools" action turns it on
/// (`src/app/chat/right-rail/preview-pane.tsx:852-860`).
pub const INSPECTABLE_BY_DEFAULT: bool = false;

/// The handoff script, run in an isolated content world on WebKit (Desktop runs
/// its preload in an isolated world too): a bubble-phase click listener in the
/// top frame (`window.top === window`) that skips `defaultPrevented` events,
/// walks `composedPath()` (handling Shadow DOM and HTML/SVG `<a>` elements),
/// admits only `https:`, `http:`, and `mailto:` targets with `target="_blank"`
/// or an external named target outside `_self`/`_parent`/`_top`, and posts the
/// click's facts; [`blank_link_external_target`] decides in Rust. Tries the
/// WebKit `hermesExternal` message handler first (`{href, trusted, button}`),
/// then falls back to WebView2's `window.chrome.webview.postMessage`
/// (`{handler: 'hermesExternal', url, href, trusted, button}`).
/// Desktop: Hermes Desktop (`preview-guest-preload.ts:35-66`).
pub const BLANK_LINK_HANDOFF_SCRIPT: &str = r#"(function(){try{if(window.top!==window)return;}catch(_){return;}document.addEventListener('click',function(e){
if(!e||e.defaultPrevented)return;
var hasPath=typeof e.composedPath==='function';
var path;try{path=hasPath?e.composedPath():(e.target?[e.target]:[]);}catch(_){path=e.target?[e.target]:[];}
if(!Array.isArray(path))path=e.target?[e.target]:[];
var a=null;
for(var i=0;i<path.length;i++){var n=path[i];if(!n)continue;
var tag=typeof n.localName==='string'?n.localName:(typeof n.tagName==='string'?n.tagName:'');
if(tag.toLowerCase()==='a'){a=n;break;}
if(!hasPath&&typeof n.closest==='function'){var c=n.closest('a[target]');if(c){a=c;break;}}}
if(!a)return;
var tgt=typeof a.target==='string'?a.target:(a.target&&typeof a.target.baseVal==='string'?a.target.baseVal:(typeof a.getAttribute==='function'?(a.getAttribute('target')||''):''));
tgt=tgt.trim();var tl=tgt.toLowerCase();
if(!tgt||tl==='_self'||tl==='_parent'||tl==='_top')return;
var raw=typeof a.href==='string'?a.href:(a.href&&typeof a.href.baseVal==='string'?a.href.baseVal:(typeof a.getAttribute==='function'?(a.getAttribute('href')||a.getAttribute('xlink:href')||''):''));
var href=raw.trim();if(!href)return;
if(typeof URL==='function'){try{var u=new URL(href,(document&&typeof document.baseURI==='string'&&document.baseURI)||undefined);
if(u.protocol!=='https:'&&u.protocol!=='http:'&&u.protocol!=='mailto:')return;href=u.href;}catch(_){return;}}
else{if(/[\u0000-\u001f\u007f]/.test(href))return;
var sm=/^([a-zA-Z][a-zA-Z0-9+.-]*):/.exec(href);if(!sm)return;
var sc=sm[1].toLowerCase();if(sc!=='mailto'&&((sc!=='https'&&sc!=='http')||href.slice(sc.length+1,sc.length+3)!=='//'))return;}
var p={href:href,trusted:e.isTrusted===true,button:e.button||0};
try{var wk=window.webkit&&window.webkit.messageHandlers&&window.webkit.messageHandlers.hermesExternal;
if(wk&&typeof wk.postMessage==='function'){wk.postMessage(p);return;}
var cw=window.chrome&&window.chrome.webview;
if(cw&&typeof cw.postMessage==='function'){cw.postMessage({handler:'hermesExternal',url:p.href,href:p.href,trusted:p.trusted,button:p.button});}}catch(_){}},false);})();"#;

// ---------------------------------------------------------------------------
// http(s) targets
// ---------------------------------------------------------------------------

/// Desktop: `PreviewHttpUrlTarget`, Hermes Desktop (`preview-url-target.ts:10-15`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlTarget {
    pub label: String,
    pub source: String,
    pub url: String,
}

/// An http(s) target the pane may navigate, with `0.0.0.0` rewritten to
/// `127.0.0.1`; every other scheme is refused.
/// Desktop: `previewHttpUrlTarget`, Hermes Desktop (`preview-url-target.ts:17-46`).
pub fn preview_http_url_target(raw_target: &str) -> Option<UrlTarget> {
    let (raw, mut url) = parse_http_url(raw_target)?;
    if url.host_str() == Some("0.0.0.0") {
        url.set_host(Some("127.0.0.1")).ok()?;
    }
    let host = match (url.host_str(), url.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_string(),
        _ => String::new(),
    };
    let path = if url.path() == "/" { "" } else { url.path() };
    Some(UrlTarget {
        label: format!("{host}{path}"),
        source: raw.to_string(),
        url: url.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::{BLANK_LINK_HANDOFF_SCRIPT, permission_deny_script};
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[test]
    fn blank_link_handoff_script_includes_webkit_and_webview2_branches() {
        let s = BLANK_LINK_HANDOFF_SCRIPT;
        let wk_pos = s
            .find("window.webkit&&window.webkit.messageHandlers&&window.webkit.messageHandlers.hermesExternal")
            .expect("webkit handler guard");
        let cw_pos = s
            .find("window.chrome&&window.chrome.webview")
            .expect("chrome.webview guard");
        assert!(wk_pos < cw_pos, "webkit branch must precede chrome.webview");
        assert!(s.contains("typeof cw.postMessage==='function'"));
        assert!(s.contains("handler:'hermesExternal'"));
        assert!(s.contains("window.top!==window"));
        assert!(s.contains("defaultPrevented"));
        assert!(s.contains("composedPath"));
        assert_eq!(s.matches("addEventListener(").count(), 1);
        assert!(s.contains("addEventListener('click'"));
        assert!(s.trim_end().ends_with("},false);})();"));
    }

    #[test]
    fn blank_link_handoff_script_passes_node_check_and_routing_contract() {
        let Ok(mut check) = Command::new("node")
            .arg("--check")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
        else {
            return;
        };
        if let Some(mut stdin) = check.stdin.take() {
            stdin
                .write_all(BLANK_LINK_HANDOFF_SCRIPT.as_bytes())
                .unwrap();
        }
        let check_out = check.wait_with_output().unwrap();
        assert!(
            check_out.status.success(),
            "node --check failed: {}",
            String::from_utf8_lossy(&check_out.stderr)
        );

        let harness = r###"
const assert = require('node:assert/strict');
const vm = require('node:vm');
const script = process.argv[1];

function mount(opts = {}) {
  const listeners = [];
  const win = {};
  if (opts.throwTop) {
    Object.defineProperty(win, 'top', { get() { throw new Error('cross-origin'); } });
  } else {
    win.top = opts.subframe ? {} : win;
  }
  if (opts.webkit !== undefined) win.webkit = opts.webkit;
  if (opts.chrome !== undefined) win.chrome = opts.chrome;
  const doc = {
    baseURI: opts.baseURI,
    addEventListener(type, fn, capture) {
      listeners.push({ type, fn, capture });
    }
  };
  const globals = { window: win, document: doc };
  if (opts.withUrl) globals.URL = URL;
  const ctx = vm.createContext(globals);
  vm.runInContext(script, ctx);
  return {
    listeners,
    click(ev) {
      for (const l of listeners) l.fn(ev);
    }
  };
}

function makeTarget(anchor, expectSel) {
  const resolved = anchor && anchor.target === undefined && anchor.tagName === undefined && anchor.localName === undefined
    ? { tagName: 'A', target: '_blank', ...anchor }
    : anchor;
  return {
    closest(sel) {
      if (expectSel) assert.equal(sel, expectSel);
      return sel === 'a[target]' ? resolved : null;
    }
  };
}

// 1. macOS WebKit branch posts { href, trusted, button } in bubble phase.
{
  const seen = [];
  const handler = { postMessage(msg) { assert.equal(this, handler); seen.push(msg); } };
  const m = mount({ webkit: { messageHandlers: { hermesExternal: handler } } });
  assert.equal(m.listeners.length, 1);
  assert.equal(m.listeners[0].type, 'click');
  assert.equal(m.listeners[0].capture, false);
  m.click({ isTrusted: true, button: 0, target: makeTarget({ href: 'https://example.com/a' }, 'a[target]') });
  assert.equal(seen.length, 1);
  assert.equal(JSON.stringify(seen[0]), JSON.stringify({ href: 'https://example.com/a', trusted: true, button: 0 }));
}

// 2. WebView2 fallback branch posts { handler, url, href, trusted, button }.
{
  const seen = [];
  const webview = { postMessage(msg) { assert.equal(this, webview); seen.push(msg); } };
  const m = mount({ chrome: { webview } });
  m.click({ isTrusted: true, button: 0, target: makeTarget({ href: 'https://example.com/b' }) });
  assert.equal(seen.length, 1);
  assert.equal(
    JSON.stringify(seen[0]),
    JSON.stringify({
      handler: 'hermesExternal',
      url: 'https://example.com/b',
      href: 'https://example.com/b',
      trusted: true,
      button: 0
    })
  );
  // Synthetic and non-primary clicks preserve untrusted/button facts for Rust gating.
  m.click({ isTrusted: false, button: 2, target: makeTarget({ href: 'https://example.com/c' }) });
  assert.equal(seen[1].trusted, false);
  assert.equal(seen[1].button, 2);
}

// 3. Both present: WebKit wins, no duplicate WebView2 delivery.
{
  let wk = 0;
  let cw = 0;
  const m = mount({
    webkit: { messageHandlers: { hermesExternal: { postMessage() { wk += 1; } } } },
    chrome: { webview: { postMessage() { cw += 1; } } }
  });
  m.click({ isTrusted: true, button: 0, target: makeTarget({ href: 'https://example.com/d' }) });
  assert.equal(wk, 1);
  assert.equal(cw, 0);
}

// 4. Missing, malformed, or throwing handlers do not throw.
for (const env of [
  {},
  { webkit: {}, chrome: {} },
  { webkit: { messageHandlers: { hermesExternal: { postMessage: 'nope' } } }, chrome: { webview: { postMessage: 123 } } },
  { chrome: { webview: { postMessage() { throw new Error('boom'); } } } }
]) {
  const m = mount(env);
  m.click({ isTrusted: true, button: 0, target: makeTarget({ href: 'https://example.com/e' }) });
}

// 5. Partial webkit falls back cleanly to chrome.webview.
{
  let cw = 0;
  const m = mount({
    webkit: { messageHandlers: {} },
    chrome: { webview: { postMessage() { cw += 1; } } }
  });
  m.click({ isTrusted: true, button: 0, target: makeTarget({ href: 'https://example.com/f' }) });
  assert.equal(cw, 1);
}

// 6. Subframe and throwing window.top fail closed without attaching listeners.
assert.equal(mount({ subframe: true, chrome: { webview: { postMessage() { throw new Error('leak'); } } } }).listeners.length, 0);
assert.equal(mount({ throwTop: true, chrome: { webview: { postMessage() { throw new Error('leak'); } } } }).listeners.length, 0);

// 7. Non-blank links, non-element targets, and empty/malformed hrefs are ignored.
{
  let calls = 0;
  const m = mount({ chrome: { webview: { postMessage() { calls += 1; } } } });
  for (const ev of [
    { isTrusted: true, button: 0, target: null },
    { isTrusted: true, button: 0, target: {} },
    { isTrusted: true, button: 0, target: makeTarget(null) },
    { isTrusted: true, button: 0, target: makeTarget({ href: '' }) },
    { isTrusted: true, button: 0, target: makeTarget({ href: '   ' }) },
    { isTrusted: true, button: 0, target: makeTarget({ href: { baseVal: '' } }) },
    { isTrusted: true, button: 0, target: makeTarget({ tagName: 'A', href: 'https://example.com/no-target' }) },
    { isTrusted: true, button: 0, target: makeTarget({ tagName: 'A', target: '_self', href: 'https://example.com/s' }) },
    { isTrusted: true, button: 0, target: makeTarget({ tagName: 'A', target: '_SELF', href: 'https://example.com/s2' }) },
    { isTrusted: true, button: 0, target: makeTarget({ tagName: 'A', target: '_parent', href: 'https://example.com/p' }) },
    { isTrusted: true, button: 0, target: makeTarget({ tagName: 'A', target: '_top', href: 'https://example.com/t' }) }
  ]) {
    m.click(ev);
  }
  assert.equal(calls, 0);
}

// 8. defaultPrevented events are skipped so page handlers do not double-open.
{
  let calls = 0;
  const m = mount({ webkit: { messageHandlers: { hermesExternal: { postMessage() { calls += 1; } } } } });
  m.click({
    isTrusted: true,
    button: 0,
    defaultPrevented: true,
    target: { tagName: 'SPAN' },
    composedPath: () => [{ tagName: 'SPAN' }, { tagName: 'A', target: '_blank', href: 'https://example.com/skip' }]
  });
  assert.equal(calls, 0);
}

// 9. composedPath resolves Shadow DOM HTML anchors and SVG anchors (baseVal).
{
  const seen = [];
  const m = mount({ webkit: { messageHandlers: { hermesExternal: { postMessage(msg) { seen.push(msg); } } } } });
  const shadowHost = { tagName: 'X-CARD' };
  const shadowLink = { tagName: 'A', target: '_blank', href: 'https://example.com/shadow' };
  m.click({
    isTrusted: true,
    button: 0,
    target: shadowHost,
    composedPath: () => [{ tagName: 'SPAN' }, shadowLink, { nodeType: 11 }, shadowHost]
  });
  const svgLink = {
    localName: 'a',
    href: { baseVal: 'https://example.com/svg' },
    target: { baseVal: 'external-tab' }
  };
  m.click({
    isTrusted: true,
    button: 0,
    target: shadowHost,
    composedPath: () => [{ localName: 'path' }, svgLink, { localName: 'svg' }]
  });
  assert.deepEqual(seen.map((x) => x.href), ['https://example.com/shadow', 'https://example.com/svg']);
}

// 10. Allowed schemes (https, http, mailto) + external named target; disallowed schemes rejected (with and without URL).
for (const withUrl of [false, true]) {
  const seen = [];
  const m = mount({
    withUrl,
    baseURI: 'http://127.0.0.1:41937/',
    webkit: { messageHandlers: { hermesExternal: { postMessage(msg) { seen.push(msg.href); } } } }
  });
  for (const href of [
    'https://example.com/ok',
    'http://example.com/ok',
    'mailto:user@example.com'
  ]) {
    m.click({
      isTrusted: true,
      button: 0,
      composedPath: () => [{ tagName: 'A', target: 'oauth', href }]
    });
  }
  for (const bad of [
    'javascript:alert(1)',
    'JAVASCRIPT:alert(1)',
    'java\tscript:alert(1)',
    'data:text/html,<script>alert(1)</script>',
    'file:///etc/passwd',
    'blob:https://example.com/1',
    'vbscript:msgbox(1)',
    'https:'
  ]) {
    m.click({
      isTrusted: true,
      button: 0,
      composedPath: () => [{ tagName: 'A', target: '_blank', href: bad }]
    });
  }
  assert.deepEqual(seen, ['https://example.com/ok', 'http://example.com/ok', 'mailto:user@example.com'], `withUrl=${withUrl}`);
}
"###;

        let vm_out = Command::new("node")
            .args(["-e", harness, BLANK_LINK_HANDOFF_SCRIPT])
            .output()
            .unwrap();
        assert!(
            vm_out.status.success(),
            "node:vm handoff check failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&vm_out.stdout),
            String::from_utf8_lossy(&vm_out.stderr)
        );
    }

    #[test]
    fn permission_deny_script_uses_null_prototype_and_ignores_proto_keys() {
        let script = permission_deny_script();
        assert!(script.contains("Object.assign(Object.create(null),{"));
        let Ok(mut check) = Command::new("node")
            .arg("--check")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
        else {
            return;
        };
        if let Some(mut stdin) = check.stdin.take() {
            stdin.write_all(script.as_bytes()).unwrap();
        }
        let check_out = check.wait_with_output().unwrap();
        assert!(
            check_out.status.success(),
            "node --check failed: {}",
            String::from_utf8_lossy(&check_out.stderr)
        );

        let harness = r###"
const assert = require('node:assert/strict');
const vm = require('node:vm');
const script = process.argv[1];
(async () => {
  const forwarded = [];
  function Permissions() {}
  Permissions.prototype.query = function(d) {
    forwarded.push(d && d.name);
    return Promise.resolve({ name: d && d.name, state: 'prompt' });
  };
  const win = { Permissions };
  const ctx = vm.createContext({ window: win, Permissions, DOMException, Promise });
  vm.runInContext(script, ctx);
  vm.runInContext('Object.prototype.polluted = 1;', ctx);
  const p = new Permissions();
  for (const name of ['camera', 'microphone', 'geolocation', 'notifications', 'clipboard-read', 'display-capture']) {
    const res = await p.query({ name });
    assert.equal(res.state, 'denied', name);
    assert.equal(res.name, name);
  }
  assert.deepEqual(forwarded, []);
  const passthrough = ['clipboard-write', 'toString', 'constructor', 'hasOwnProperty', 'valueOf', '__proto__', 'isPrototypeOf', 'polluted'];
  for (const name of passthrough) {
    const res = await p.query({ name });
    assert.equal(res.state, 'prompt', name);
  }
  assert.deepEqual(forwarded, passthrough);
  assert.equal((await p.query(null)).state, 'prompt');
  assert.equal((await p.query(undefined)).state, 'prompt');
  assert.equal((await p.query({})).state, 'prompt');
})().catch((err) => { console.error(err); process.exit(1); });
"###;
        let vm_out = Command::new("node")
            .args(["-e", harness, &script])
            .output()
            .unwrap();
        assert!(
            vm_out.status.success(),
            "node:vm permission check failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&vm_out.stdout),
            String::from_utf8_lossy(&vm_out.stderr)
        );
    }

    #[test]
    fn external_and_http_target_reject_controls_and_missing_double_slash() {
        use super::{
            GuestClick, GuestTarget, admit_external_url, blank_link_external_target,
            is_permission_allowed, preview_http_url_target,
        };

        for good in [
            "http://example.com",
            "  HTTPS://Example.COM/path?a=1  ",
            "http://127.0.0.1:8080/ok",
        ] {
            assert!(admit_external_url(good), "{good:?}");
            assert!(preview_http_url_target(good).is_some(), "{good:?}");
        }
        for bad in [
            "",
            "   ",
            "ééé",
            "http:example.com",
            "http:/example.com",
            "http:\\\\example.com",
            "https:example.com",
            "http://",
            "https://",
            "ht\ttp://example.com",
            "https://example.com/\0foo",
            "https://example.com/\r\nfoo",
            "https://example.com/\tfoo",
            "https://example.com\n",
            "https://example.com\r",
            "https://example.com\t",
            "https://example.com/\x1b",
            "https://example.com/\x7f",
            "https://example.com/\u{0085}",
            "https://example.com/\u{009b}",
            "-a Calculator",
        ] {
            assert!(!admit_external_url(bad), "{bad:?}");
            assert_eq!(preview_http_url_target(bad), None, "{bad:?}");
            let click = GuestClick {
                button: Some(0),
                is_trusted: Some(true),
                target: GuestTarget::Element {
                    blank_anchor_href: Some(bad),
                },
            };
            assert_eq!(blank_link_external_target(&click), None, "{bad:?}");
        }
        for unknown in ["", "FULLSCREEN", " fullscreen ", "fullscreen\n", "unknown"] {
            assert!(!is_permission_allowed(unknown), "{unknown:?}");
        }
    }
}
