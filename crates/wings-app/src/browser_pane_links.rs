//! Transcript link context-menu host helpers: remote-gateway detection, `mailto:` external
//! hand-off, and on-click remote-loopback URL resolution (`Copy resolved URL`).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use gpui::{ClipboardEntry, ClipboardItem, Context};
use wings_platform::external_terminal::is_local_gateway_url;
use wings_protocol::ssh_remote::{
    forward_loopback_blocking, is_ssh, loopback_port, rewrite_loopback_url,
};
use wings_webview::embed::UpstreamError;
use wings_webview::guards::real_web_view_denied;

use super::{EXT_FAIL, is_web_href, open_external_with, warn_toast};
use crate::live_bridge::run_off_thread;
use crate::workspace::{ConnectionMode, WingsWorkspace};

type Ws = WingsWorkspace;
type WsCx<'a> = Context<'a, Ws>;

/// Returns `true` when connected to a remote gateway (non-loopback HTTP/S, SSH, or cloud),
/// matching Desktop `isRemoteGateway()` (`lib/media.ts:552`).
pub(crate) fn is_remote_gateway(ws: &Ws) -> bool {
    if !ws.is_live_mode() || ws.connection_mode != ConnectionMode::Connected {
        return false;
    }
    let Some(conn) = ws.secondary.upstream().active_connection() else {
        return false;
    };
    ws.workspace
        .sidebar
        .is_cloud_connection(&ws.workspace.connection_id)
        || is_ssh(&conn.url)
        || !is_local_gateway_url(&conn.url)
}

/// Validates and opens a `mailto:` URL through [`wings_platform::open_url_safely`], keeping
/// `javascript:`, `file:`, `data:`, and webview guest `admit_external_url` strictly HTTP(S).
pub(super) fn try_open_external_mailto(ws: &mut Ws, url: &str, cx: &mut WsCx<'_>) -> bool {
    let trimmed = url.trim();
    if !trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("mailto:"))
    {
        return false;
    }
    let Some(trimmed) = validate_mailto(url) else {
        warn_toast(ws, EXT_FAIL, None, cx);
        return true;
    };
    open_external_with(ws, trimmed, open_mailto_platform, cx);
    true
}

pub(super) fn launch(
    ws: &mut Ws,
    url: &str,
    external: impl FnOnce(&str) -> Result<(), UpstreamError> + Send + 'static,
    cx: &mut WsCx<'_>,
    done: impl FnOnce(&mut Ws, bool, &mut WsCx<'_>) + 'static,
) {
    let owner = super::BrowserPaneScope::capture(ws, cx);
    let target = url.to_owned();
    let address = target.clone();
    crate::open_failed::launch_in(
        ws,
        cx,
        move || external(&target),
        move |ws, result, cx| {
            let ok = matches!(result, Some(Ok(())));
            #[cfg(test)]
            if ok {
                super::hotkey_tests::record_external(&address);
            }
            if !ok {
                let current = super::BrowserPaneScope::capture(ws, cx);
                if owner == current || owner.same_chat(&current) {
                    crate::open_failed::show(ws, &address, false, cx);
                }
            }
            done(ws, ok, cx);
        },
    );
}

pub(super) fn open_then(
    ws: &mut Ws,
    url: &str,
    window: Option<&mut gpui::Window>,
    stay: bool,
    cx: &mut WsCx<'_>,
    done: impl FnOnce(&mut Ws, bool, &mut WsCx<'_>) + 'static,
) -> super::OpenLinkOutcome {
    use super::OpenLinkOutcome::{FallbackExternal, OpenedExternal};
    let outcome = super::route_link(ws, url, window, stay, cx);
    match &outcome {
        OpenedExternal(target) | FallbackExternal(target) => {
            launch(ws, target, super::open_external_url, cx, done)
        }
        _ => done(ws, outcome.succeeded(), cx),
    }
    outcome
}

pub(super) fn validate_mailto(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if raw.chars().any(char::is_control) || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let rest = trimmed
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("mailto:"))
        .map(|_| &trimmed[7..])?;
    if rest.starts_with("//") || rest.starts_with('\\') {
        return None;
    }
    let path = rest.split(['?', '#']).next().unwrap_or("");
    if path.is_empty()
        || trimmed
            .chars()
            .any(|c| matches!(c, '"' | '\'' | '<' | '>' | '\\' | '`'))
    {
        return None;
    }
    Some(trimmed)
}

pub(super) fn open_mailto_platform(url: &str) -> Result<(), UpstreamError> {
    if validate_mailto(url).is_none() {
        return Err(UpstreamError::Forbidden(
            "external URL rejected by mailto policy".to_owned(),
        ));
    }
    let (wv_denied, pl_denied) = (
        real_web_view_denied(),
        wings_platform::real_web_view_denied(),
    );
    if wv_denied && !pl_denied {
        return Ok(());
    }
    match wings_platform::open_url_safely(url) {
        Ok(()) => Ok(()),
        Err(err) if err == "external open disabled in test" && (wv_denied || pl_denied) => Ok(()),
        Err(err) if err.starts_with("external URL") => Err(UpstreamError::Forbidden(err)),
        Err(err) if err.starts_with("external open unsupported") => {
            Err(UpstreamError::Unsupported(err))
        }
        Err(err) => Err(UpstreamError::Transport(err)),
    }
}

/// Compact fingerprint of the current clipboard item so an async `Copy resolved URL` forward
/// never overwrites something the user copied while waiting (without retaining large image bytes).
fn clipboard_fingerprint(item: Option<&ClipboardItem>) -> (usize, u64) {
    let Some(item) = item else {
        return (0, 0);
    };
    let mut h = DefaultHasher::new();
    let entries = item.entries();
    entries.len().hash(&mut h);
    for entry in entries {
        match entry {
            ClipboardEntry::String(s) => {
                0u8.hash(&mut h);
                s.text.hash(&mut h);
                s.metadata.hash(&mut h);
            }
            ClipboardEntry::Image(img) => {
                1u8.hash(&mut h);
                img.id.hash(&mut h);
                (img.format as u8).hash(&mut h);
                img.bytes().len().hash(&mut h);
                img.bytes().hash(&mut h);
            }
            ClipboardEntry::ExternalPaths(paths) => {
                2u8.hash(&mut h);
                paths.0.len().hash(&mut h);
                for p in &paths.0 {
                    p.hash(&mut h);
                }
            }
        }
    }
    (entries.len().max(1), h.finish())
}

fn finish_resolved_copy(
    ws: &Ws,
    conn_gen: u64,
    copy_gen: u64,
    clip_before: (usize, u64),
    resolved: String,
    cx: &mut WsCx<'_>,
) {
    if ws.live.connection_generation != conn_gen || ws.browser_pane.resolve_copy_gen != copy_gen {
        return;
    }
    if clipboard_fingerprint(cx.read_from_clipboard().as_ref()) != clip_before {
        return;
    }
    cx.write_to_clipboard(ClipboardItem::new_string(resolved));
}

/// Resolves `url` for a remote loopback target (opening/reusing an SSH forward only on this
/// click, matching Desktop `reachablePreviewUrl` in `lib/preview-reach.ts:15-26`) and copies the
/// result to the clipboard. Falls back to copying `url` when local, non-SSH, or forwarding fails.
/// If the user copies something else (or starts another resolved copy) while the forward runs,
/// the clipboard is left untouched.
pub(crate) fn copy_resolved_url(ws: &mut Ws, url: &str, cx: &mut WsCx<'_>) {
    if !is_web_href(url) {
        return;
    }
    ws.browser_pane.resolve_copy_gen = ws.browser_pane.resolve_copy_gen.wrapping_add(1);
    let copy_gen = ws.browser_pane.resolve_copy_gen;
    let gw = is_remote_gateway(ws)
        .then(|| ws.secondary.upstream().active_connection().map(|c| c.url))
        .flatten()
        .filter(|u| is_ssh(u));
    let Some((gateway_url, remote_port)) = gw.zip(loopback_port(url)) else {
        cx.write_to_clipboard(ClipboardItem::new_string(url.to_owned()));
        return;
    };
    let conn_gen = ws.live.connection_generation;
    let clip_before = clipboard_fingerprint(cx.read_from_clipboard().as_ref());
    let raw = url.to_owned();
    cx.spawn(async move |weak, cx| {
        let resolved = run_off_thread("wings-preview-reach", move || {
            forward_loopback_blocking(&gateway_url, remote_port)
                .and_then(|local| rewrite_loopback_url(&raw, local))
                .unwrap_or(raw)
        })
        .await;
        if let Some(resolved) = resolved {
            let _ = weak.update(cx, |ws, cx| {
                finish_resolved_copy(ws, conn_gen, copy_gen, clip_before, resolved, cx);
            });
        }
    })
    .detach();
}

#[cfg(test)]
pub(super) fn copy_resolved_with_receiver_for_test(
    ws: &mut Ws,
    rx: tokio::sync::oneshot::Receiver<String>,
    cx: &mut WsCx<'_>,
) {
    ws.browser_pane.resolve_copy_gen = ws.browser_pane.resolve_copy_gen.wrapping_add(1);
    let copy_gen = ws.browser_pane.resolve_copy_gen;
    let conn_gen = ws.live.connection_generation;
    let clip_before = clipboard_fingerprint(cx.read_from_clipboard().as_ref());
    cx.spawn(async move |weak, cx| {
        if let Ok(resolved) = rx.await {
            let _ = weak.update(cx, |ws, cx| {
                finish_resolved_copy(ws, conn_gen, copy_gen, clip_before, resolved, cx);
            });
        }
    })
    .detach();
}
