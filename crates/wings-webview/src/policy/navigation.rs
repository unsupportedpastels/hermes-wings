use std::path::PathBuf;

use super::file_scope::{FileScopeContext, file_pin_for, real_local_path};
use super::redact::{same_url_without_fragment, without_fragment};
use super::scheme::{FileGate, PREVIEW_SCHEME};
use super::stream::file_load_allowed;

// ---------------------------------------------------------------------------
// Navigation
// ---------------------------------------------------------------------------

/// One navigation the web view is about to make.
#[derive(Clone, Debug)]
pub struct NavRequest<'a> {
    pub url: &'a str,
    pub main_frame: bool,
    /// Wings asked for it (address bar, agent, back/forward, reload), not the page.
    pub from_host: bool,
    /// The page asked for a download (`<a download>`).
    pub download: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavBlock {
    /// A non-web scheme (`mailto:`, custom). Hermes Desktop routes these through the
    /// `openExternal` permission, which the preview policy denies
    /// (Hermes Desktop (`preview-guest-permissions.ts:16-20`)).
    ExternalProtocol,
    /// A `file:` load the gate refuses (Hermes Desktop (`preview-file-scope.ts:22-41,163-172`)).
    FileNotAllowed,
    /// A page navigating its top frame to `data:`; Hermes Desktop's guest
    /// (`src/app/chat/right-rail/preview-pane.tsx:1119-1124`) refuses
    /// renderer-initiated top-level `data:` navigations.
    TopLevelData,
    /// A page navigating its top frame to a loopback `/api/*` proxy endpoint.
    LoopbackApi,
}

/// Hermes Desktop error code for a cross-scheme server redirect to `file:`.
pub const ERR_UNSAFE_REDIRECT: i32 = -311;

/// How a blocked navigation maps to Desktop's preview pane UX (B7; data only,
/// no UI in this lane):
/// - server redirect to `file:` -> `-311` `ERR_UNSAFE_REDIRECT`, shown as
///   `'Preview failed to load'` / `'Try again'` (`en_preview_web.ts:10-11`,
///   `preview-pane.tsx:234,314,1232-1240`);
/// - meta / JS / link local-resource block on the main frame -> page stays,
///   console level 3 `'Not allowed to load local resource: <url>'`;
/// - subframe block -> `isMainFrame: false`, ignored at `preview-pane.tsx:1228`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavBlockKind {
    UnsafeRedirect,
    LocalResource,
    Subframe,
    NavigationDenied,
}

impl NavBlockKind {
    pub fn err_code(self) -> Option<i32> {
        match self {
            Self::UnsafeRedirect => Some(ERR_UNSAFE_REDIRECT),
            _ => None,
        }
    }

    pub fn console_message(self, display_url: &str) -> Option<String> {
        match self {
            Self::LocalResource | Self::Subframe => {
                Some(format!("Not allowed to load local resource: {display_url}"))
            }
            Self::UnsafeRedirect | Self::NavigationDenied => None,
        }
    }
}

/// Classifies a [`NavBlock`] for the future browser pane (B7).
pub fn nav_block_kind(
    reason: &NavBlock,
    main_frame: bool,
    is_server_redirect: bool,
    chain_tainted: bool,
) -> NavBlockKind {
    match reason {
        NavBlock::FileNotAllowed if !main_frame => NavBlockKind::Subframe,
        NavBlock::FileNotAllowed if is_server_redirect => NavBlockKind::UnsafeRedirect,
        NavBlock::FileNotAllowed if chain_tainted => NavBlockKind::LocalResource,
        _ => NavBlockKind::NavigationDenied,
    }
}

/// Resolves a [`NavDecision`] for `target_is_main` (`None` means `_blank` /
/// `window.open`, `Some(true)` main frame, `Some(false)` subframe).
/// A local `LoadFile` re-pin must never navigate the current tab for a
/// new-window request (Hermes Desktop (`window-open-policy.ts:46-58`), B4 / A5).
pub fn resolve_target_decision(decision: NavDecision, target_is_main: Option<bool>) -> NavDecision {
    match decision {
        NavDecision::LoadFile { .. } if target_is_main != Some(true) => {
            NavDecision::Block(NavBlock::FileNotAllowed)
        }
        other => other,
    }
}

/// Whether a `WKNavigationAction` is host-initiated. Back/forward (2) and
/// reload (3) are page-triggerable (`history.back()`, `location.reload()`),
/// so they are NEVER `from_host` (B1).
pub fn from_host_for_action(consumed_host_load: bool, download: bool) -> bool {
    !download && consumed_host_load
}

/// Whether a `WKURLSchemeTask`'s `mainDocumentURL` hint allows checking a
/// pending document approval. `WKURLSchemeTask` exposes no `WKNavigation*`
/// (`WKURLSchemeTask.h:33-37`), and `NSURLRequest.mainDocumentURL` is
/// nullable (`NSURLRequest.h:231,316`), so missing or mismatched values
/// fail closed (B2 / A11b).
pub fn scheme_task_main_doc_ok(main_doc_url: &str, request_url: &str) -> bool {
    !main_doc_url.is_empty() && same_url_without_fragment(main_doc_url, request_url)
}

/// Query parameter carrying the host-minted, single-use, 256-bit capability
/// token binding a `hermes-preview:` document approval to its host load (B3).
pub const PREVIEW_CAP_PARAM: &str = "_hcap";

/// Mints a fresh 256-bit (64 lowercase hex chars) unguessable capability
/// token from the OS CSPRNG (`rand 0.9.5` -> `getrandom 0.3.4`, already in
/// `Cargo.toml` / `Cargo.lock`).
pub fn mint_capability_token() -> String {
    use rand::RngCore;
    use std::fmt::Write;
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(64);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Constant-time byte-slice equality (returns `false` on length mismatch).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// Extracts the single `_hcap` capability token from `url`'s query string.
/// Returns `None` if absent, empty, or duplicated (parameter pollution).
pub fn extract_capability_param(url: &str) -> Option<&str> {
    let before_frag = without_fragment(url);
    let (_, query) = before_frag.split_once('?')?;
    let mut found: Option<&str> = None;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == PREVIEW_CAP_PARAM
        {
            if found.is_some() || v.is_empty() {
                return None;
            }
            found = Some(v);
        } else if pair == PREVIEW_CAP_PARAM {
            return None;
        }
    }
    found
}

/// Strips any `_hcap` capability parameter from `url`, preserving all other
/// query parameters and `#fragment`.
pub fn strip_capability_param(url: &str) -> String {
    let (before_frag, frag) = match url.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (url, None),
    };
    let Some((base, query)) = before_frag.split_once('?') else {
        return url.to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|p| {
            let k = p.split_once('=').map(|(k, _)| k).unwrap_or(p);
            k != PREVIEW_CAP_PARAM
        })
        .collect();
    let mut out = base.to_string();
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out
}

/// Returns `url` with any existing `_hcap` replaced by `_hcap=<cap>`
/// (before `#fragment`).
pub fn with_capability_param(url: &str, cap: &str) -> String {
    let cleaned = strip_capability_param(url);
    let (before_frag, frag) = match cleaned.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (cleaned.as_str(), None),
    };
    let mut out = String::with_capacity(url.len() + PREVIEW_CAP_PARAM.len() + cap.len() + 2);
    out.push_str(before_frag);
    out.push(if before_frag.contains('?') { '&' } else { '?' });
    out.push_str(PREVIEW_CAP_PARAM);
    out.push('=');
    out.push_str(cap);
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavDecision {
    Allow,
    Block(NavBlock),
    /// Save instead of showing (Hermes Desktop's default save flow).
    Download,
    /// A page navigation to a local file inside the current pin whose own pin
    /// differs (a raw `file:` link, or a link into a subfolder): cancel it and
    /// load the file afresh through its own pin's `hermes-preview:` token.
    /// `read_access` is that pin's key ([`FilePin::read_access`](super::FilePin::read_access)). `suffix` is
    /// the link's `?query` and `#fragment` ([`url_suffix`]), appended to the new
    /// page URL as Hermes Desktop keeps them on a `file:` navigation (Desktop's
    /// verdict ignores both, Hermes Desktop (`preview-file-scope.ts:53-61`)).
    LoadFile {
        path: PathBuf,
        read_access: PathBuf,
        suffix: String,
    },
}

pub(super) fn scheme_of(url: &str) -> String {
    url.split_once(':')
        .map(|(s, _)| s.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

/// True when `url` uses a local document scheme (`file:` or `hermes-preview:`).
pub fn is_local_scheme(url: &str) -> bool {
    matches!(scheme_of(url).as_str(), "file" | PREVIEW_SCHEME)
}

/// True when `url` uses any non-empty scheme other than `file:` or
/// `hermes-preview:` (e.g. `http:`, `https:`, `about:`, `data:`, `blob:`,
/// `javascript:`). Empty URLs return `false` so an unset initial `sourceFrame`
/// URL does not falsely taint a fresh host load.
pub fn is_non_local_scheme(url: &str) -> bool {
    let s = scheme_of(url);
    !s.is_empty() && !matches!(s.as_str(), "file" | PREVIEW_SCHEME)
}

/// Decide one navigation the web view's delegate sees (main frame or frame).
/// The download flag is honored only for a URL the rules allow, so a
/// `<a download>` never reaches a file the gate refuses
/// (Hermes Desktop (`preview-file-scope.ts:163-172`) sees downloads too).
pub fn decide_navigation(req: &NavRequest, gate: &FileGate, ctx: &FileScopeContext) -> NavDecision {
    decide_navigation_in_chain(req, gate, ctx, false)
}

/// True when `raw` targets a loopback `http://` `/api` or `/api/*` endpoint
/// (including default port 80 and IPv6 loopback `[::1]`).
/// Note: `decide_navigation_in_chain` does not receive `is_portal` or the
/// pinned `portal_origin`, so this guards all loopback `/api/*` top-level
/// document navigations.
fn is_loopback_api_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    if parsed.scheme() != "http" || parsed.port_or_known_default().is_none_or(|p| p == 0) {
        return false;
    }
    let is_loopback = match parsed.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    if !is_loopback {
        return false;
    }
    let decoded = percent_encoding::percent_decode_str(parsed.path()).decode_utf8_lossy();
    let mut segs = decoded
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".");
    segs.next().is_some_and(|s| s.eq_ignore_ascii_case("api"))
}

/// Like [`decide_navigation`], additionally taking whether the navigation's
/// chain has touched any non-local origin (`http:`, `https:`, `about:`,
/// `data:`, `blob:`, `javascript:`, or any other non-local scheme). When
/// `chain_tainted` is `true`, no `file:` or `hermes-preview:` target may ever
/// load or re-pin, regardless of the committed document, pin, `from_host`, or
/// download flag (matching Hermes Desktop's cross-scheme barrier).
pub fn decide_navigation_in_chain(
    req: &NavRequest,
    gate: &FileGate,
    ctx: &FileScopeContext,
    chain_tainted: bool,
) -> NavDecision {
    let has_ctrl = req.url.bytes().any(|b| b < 0x20 || b == 0x7f);
    let decision = match scheme_of(req.url).as_str() {
        "http"
            if !has_ctrl
                && req.main_frame
                && !req.from_host
                && !req.download
                && is_loopback_api_url(req.url) =>
        {
            NavDecision::Block(NavBlock::LoopbackApi)
        }
        "http" | "https" | "about" | "blob" if !has_ctrl => NavDecision::Allow,
        // Saving a data: URL renders nothing; Hermes Desktop refuses only a
        // page-started top-level data: *document*.
        "data" if req.url.contains('\0') => NavDecision::Block(NavBlock::ExternalProtocol),
        "data" if req.download => NavDecision::Allow,
        "data" if req.main_frame && !req.from_host => NavDecision::Block(NavBlock::TopLevelData),
        "data" => NavDecision::Allow,
        "file" if !has_ctrl => decide_raw_file(req, gate, ctx, chain_tainted),
        "file" => NavDecision::Block(NavBlock::FileNotAllowed),
        PREVIEW_SCHEME if !has_ctrl => decide_preview(req, gate, ctx, chain_tainted),
        PREVIEW_SCHEME => NavDecision::Block(NavBlock::FileNotAllowed),
        _ => NavDecision::Block(NavBlock::ExternalProtocol),
    };
    match decision {
        NavDecision::Allow if req.download => NavDecision::Download,
        NavDecision::LoadFile { .. } if req.download => NavDecision::Download,
        other => other,
    }
}

/// Downgrades an otherwise allowed or downloadable navigation to
/// [`NavDecision::Block`] with [`NavBlock::LoopbackApi`] when `blocked` is
/// `true` (for example a preview pane navigating or redirecting to the
/// embedded loopback server origin).
pub fn apply_blocked_origin(decision: NavDecision, blocked: bool) -> NavDecision {
    if blocked {
        match decision {
            NavDecision::Allow | NavDecision::Download => NavDecision::Block(NavBlock::LoopbackApi),
            other => other,
        }
    } else {
        decision
    }
}

/// A raw `file:` URL a page (or a frame) navigates to. Local files are shown
/// only through `hermes-preview:`, so the main frame is re-pointed at the
/// file's own pin ([`NavDecision::LoadFile`]). Desktop opens any non-sensitive
/// file as the top-level page (`previewFileVerdict`,
/// Hermes Desktop (`preview-file-scope.ts:32-34`)) when a local page links to it, and
/// Hermes Desktop refuses a `file:` navigation or redirect from any non-local
/// origin, so `chain_tainted` must be `false` and a local document must be
/// committed. Frames are refused (a frame cannot be re-pointed from the host;
/// relative links already resolve to the scheme URL), and a download must lie
/// inside the committed pin.
fn decide_raw_file(
    req: &NavRequest,
    gate: &FileGate,
    ctx: &FileScopeContext,
    chain_tainted: bool,
) -> NavDecision {
    let block = NavDecision::Block(NavBlock::FileNotAllowed);
    if chain_tainted || gate.pin().is_none() || (!req.main_frame && !req.download) {
        return block;
    }
    if req.download && !file_load_allowed(req.url, false, Some(gate), ctx) {
        return block;
    }
    match (real_local_path(req.url, ctx), file_pin_for(req.url, ctx)) {
        (Some(path), Some(pin)) => NavDecision::LoadFile {
            path,
            read_access: pin.read_access().to_path_buf(),
            suffix: url_suffix(req.url),
        },
        _ => block,
    }
}

/// A `hermes-preview:` navigation.
/// - Host loads (address bar, agent, back/forward, reload): a document whose
///   pin is its origin's pin (never allowed when `chain_tainted`).
/// - Page-started top-level loads: only from the committed document's origin
///   (token and secret; Hermes Desktop refuses web -> `file:` navigations and
///   redirects). A document of the same pin loads in place; any other
///   non-sensitive file or folder re-pins under its own origin (Desktop: every
///   non-sensitive top-level load, Hermes Desktop (`preview-file-scope.ts:32-34`)),
///   which covers sibling and parent folders, other files of a shared folder,
///   and `../` after a re-pin into a subfolder. A download must lie inside the
///   pin.
/// - Frames: inside the committed pin and origin (never when `chain_tainted`).
fn decide_preview(
    req: &NavRequest,
    gate: &FileGate,
    ctx: &FileScopeContext,
    chain_tainted: bool,
) -> NavDecision {
    let block = NavDecision::Block(NavBlock::FileNotAllowed);
    if chain_tainted {
        return block;
    }
    let (Some(origin), Some(file)) = (gate.origin_of_url(req.url), gate.file_url_for(req.url))
    else {
        return block;
    };
    let Some(path) = real_local_path(&file, ctx) else {
        return block;
    };
    let committed = gate.is_committed(origin);
    let inside_committed = committed && file_load_allowed(&file, false, Some(gate), ctx);
    if !req.main_frame {
        return if inside_committed {
            NavDecision::Allow
        } else {
            block
        };
    }
    let Some(pin) = file_pin_for(&file, ctx) else {
        return block;
    };
    let own_pin = pin.read_access() == origin.key;
    if req.from_host {
        return if own_pin { NavDecision::Allow } else { block };
    }
    if !committed {
        return block;
    }
    if own_pin {
        // Directory listings require `main_frame = true` in `preview_request_path`;
        // re-route page-initiated directory links through `load_preview` so they
        // receive a fresh host-minted capability token (B3).
        if !req.from_host && path.is_dir() {
            return NavDecision::LoadFile {
                path,
                read_access: pin.read_access().to_path_buf(),
                suffix: url_suffix(req.url),
            };
        }
        return NavDecision::Allow;
    }
    if req.download && !inside_committed {
        return block;
    }
    NavDecision::LoadFile {
        path,
        read_access: pin.read_access().to_path_buf(),
        suffix: url_suffix(req.url),
    }
}

/// The `?query#fragment` of `url` as the URL parser serialized them (the
/// query percent-encoded, so it holds no `#`), or `""`. It only ever follows
/// the path: the file path and the secret segment come from the path alone
/// ([`FileGate::file_url_for`]), so a query can neither name a file nor carry
/// or replace the secret. WebKit never sends the fragment to the scheme
/// handler; it stays client-side.
pub fn url_suffix(url: &str) -> String {
    let Ok(parsed) = url::Url::parse(url) else {
        return String::new();
    };
    let query = parsed.query().map(|q| format!("?{q}")).unwrap_or_default();
    let fragment = parsed
        .fragment()
        .map(|f| format!("#{f}"))
        .unwrap_or_default();
    format!("{query}{fragment}")
}

/// Host-initiated main-frame URL waiting for its navigation decision.
/// Bounded to the single latest host URL so an older cancelled load can never
/// linger and elevate a later page-initiated navigation. Fragments are ignored
/// when matching because WebKit may drop `#fragment` from
/// `WKNavigationAction.request.URL` while keeping it on the page URL; scheme,
/// authority, path secret, path, and query must match byte for byte.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostLoads {
    pending: Option<String>,
}

impl HostLoads {
    pub fn push(&mut self, url: String) {
        self.pending = Some(url);
    }
    /// Consumes a matching pending host load once (ignoring only `#fragment`).
    pub fn take(&mut self, url: &str) -> bool {
        if self.matches(url) {
            self.pending = None;
            true
        } else {
            false
        }
    }
    /// Non-consuming check whether `url` matches the pending host load
    /// (ignoring only `#fragment`). When the pending host load carries a
    /// `_hcap` capability token, compares it in constant time and rejects
    /// missing, empty, or duplicate `_hcap` parameters (B3).
    pub fn matches(&self, url: &str) -> bool {
        let Some(expected) = self.pending.as_deref() else {
            return false;
        };
        if let Some(ec) = extract_capability_param(expected) {
            let Some(gc) = extract_capability_param(url) else {
                return false;
            };
            if !constant_time_eq(ec.as_bytes(), gc.as_bytes()) {
                return false;
            }
        }
        same_url_without_fragment(expected, url)
    }
    /// Whether the pending host load carries a single non-empty `_hcap`
    /// capability token.
    pub fn has_capability(&self) -> bool {
        self.pending
            .as_deref()
            .and_then(extract_capability_param)
            .is_some()
    }
    /// Strict check requiring BOTH a pending capability token AND a
    /// constant-time match on `url` (used by `macos.rs` and `RecordingWebView`).
    pub fn matches_cap(&self, url: &str) -> bool {
        self.has_capability() && self.matches(url)
    }
    /// Clears any pending host-load record.
    pub fn clear(&mut self) {
        self.pending = None;
    }
    pub fn len(&self) -> usize {
        usize::from(self.pending.is_some())
    }
    pub fn is_empty(&self) -> bool {
        self.pending.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decide_navigation_blocks_control_chars_and_preserves_multiline_data() {
        let gate = FileGate::default();
        let ctx = FileScopeContext::default();
        let req = |url: &str, main_frame, from_host, download| {
            decide_navigation(
                &NavRequest {
                    url,
                    main_frame,
                    from_host,
                    download,
                },
                &gate,
                &ctx,
            )
        };
        for bad in [
            "http://example.com\r\n/x",
            "https://example.com\0/x",
            "http\t://example.com/",
            "\nhttps://example.com/",
            "about:blank\x7f",
            "blob:https://example.com/1\n",
            "data:text/plain,hi\0there",
        ] {
            assert_eq!(
                req(bad, false, true, false),
                NavDecision::Block(NavBlock::ExternalProtocol),
                "{bad:?}"
            );
        }
        for bad_local in [
            "file:///tmp/in\tdex.html",
            "file\r:///tmp/index.html",
            "hermes-preview://tok/sec/a\nb",
            "hermes-preview://tok/sec/a\0b",
        ] {
            assert_eq!(
                req(bad_local, true, true, false),
                NavDecision::Block(NavBlock::FileNotAllowed),
                "{bad_local:?}"
            );
        }
        assert_eq!(
            req("data:text/html,\n<p>ok</p>", false, false, false),
            NavDecision::Allow
        );
    }

    #[test]
    fn apply_blocked_origin_blocks_allow_and_download_only_when_enabled() {
        assert_eq!(
            apply_blocked_origin(NavDecision::Allow, true),
            NavDecision::Block(NavBlock::LoopbackApi)
        );
        assert_eq!(
            apply_blocked_origin(NavDecision::Download, true),
            NavDecision::Block(NavBlock::LoopbackApi)
        );
        assert_eq!(
            apply_blocked_origin(NavDecision::Block(NavBlock::FileNotAllowed), true),
            NavDecision::Block(NavBlock::FileNotAllowed)
        );
        assert_eq!(
            apply_blocked_origin(NavDecision::Allow, false),
            NavDecision::Allow
        );
    }
}
