//! Opens Overview panel items (artifacts, files, images, and web links) in their right-panel
//! preview instead of jumping the whole window to Library.
//!
//! Matches Hermes Desktop `584faaea` `app/redesign/overview-pane.tsx:490-523` and
//! `lib/local-preview.ts:856-890`. Missing, invalid, or foreign-remote paths render a clear
//! notice inside `Tool::Files` without issuing a wrong-host `/api/fs` request.

use std::sync::Arc;

use gpui::Window;
use wings_i18n::generated::strings as s;
use wings_protocol::chat_items::ArtifactKind;
use wings_transcript::model::AttachmentImageFormat;

use super::files::api::{self, Entry};
use super::files::markdown_links::{percent_decode_strict, strip_local_file_url};
use super::{Cx, Tool, Ws, artifacts, files, open, otg, warn};
use crate::live_client::media_fetch;
use crate::workspace::ConnectionMode;
use crate::workspace_actions::browser_pane;
use crate::workspace_actions::session_actions::image_lightbox;

fn is_windows_drive(raw: &str) -> bool {
    let b = raw.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

fn display_name(label: &str, path: &str) -> String {
    let trimmed = label.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    path.rsplit(['/', '\\'])
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or(path)
        .to_owned()
}

fn mime_of(format: AttachmentImageFormat) -> &'static str {
    match format {
        AttachmentImageFormat::Png => "image/png",
        AttachmentImageFormat::Jpeg => "image/jpeg",
        AttachmentImageFormat::Webp => "image/webp",
        AttachmentImageFormat::Gif => "image/gif",
    }
}

fn try_open_artifact(ws: &mut Ws, id: &str, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    let explicit = id.strip_prefix("artifact:");
    let slug = explicit.unwrap_or(id);
    if let Some(newest) = ws
        .workspace
        .transcript
        .artifacts
        .get(slug)
        .and_then(|a| a.versions.last())
        .cloned()
    {
        artifacts::open(ws, slug.to_owned(), newest, window, cx);
        return true;
    }
    if explicit.is_some() {
        warn(ws, s::PREVIEW_UNAVAILABLE, None, cx);
        return true;
    }
    false
}

fn resolve_target_path(raw: &str, cwd: Option<&str>) -> Option<String> {
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    let decoded = if raw
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
    {
        let stripped = strip_local_file_url(raw)?;
        let stripped = stripped.split(['?', '#']).next().unwrap_or("");
        percent_decode_strict(stripped)?
    } else {
        raw.to_owned()
    };
    if decoded.is_empty()
        || decoded.chars().any(char::is_control)
        || decoded.starts_with("//")
        || decoded.starts_with("\\\\")
        || decoded == "~"
        || decoded.starts_with("~/")
        || decoded.starts_with("~\\")
    {
        return None;
    }
    if decoded.starts_with('/') || is_windows_drive(&decoded) {
        Some(decoded)
    } else {
        let base = cwd.map(str::trim).filter(|c| !c.is_empty())?;
        Some(api::join(base, &decoded))
    }
}

fn open_held(
    ws: &mut Ws,
    name: String,
    path: String,
    title: &'static str,
    body: &'static str,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    let entry = Entry {
        name,
        path,
        is_dir: false,
    };
    open(ws, Tool::Files, window, cx);
    files::show_held(ws, entry, title, Some(body.to_owned()), cx);
}

/// Dispatches `OverviewAction::OpenItem(id)` to the matching preview panel.
pub(crate) fn open_overview_item(ws: &mut Ws, id: &str, window: &mut Window, cx: &mut Cx<'_>) {
    if try_open_artifact(ws, id, window, cx) {
        return;
    }
    let Some(item) = ws
        .workspace
        .overview
        .items
        .items
        .iter()
        .find(|i| i.id == id)
        .cloned()
    else {
        return;
    };
    if browser_pane::is_web_href(&item.href) {
        browser_pane::open_link(ws, &item.href, Some(window), cx);
        return;
    }
    if browser_pane::is_web_href(&item.value) {
        browser_pane::open_link(ws, &item.value, Some(window), cx);
        return;
    }
    if item.kind == ArtifactKind::Link {
        warn(ws, s::PREVIEW_UNAVAILABLE, None, cx);
        return;
    }
    let raw = if !item.value.trim().is_empty() {
        item.value.trim()
    } else {
        item.href.trim()
    };
    let raw = raw
        .strip_prefix('`')
        .and_then(|s| s.strip_suffix('`'))
        .unwrap_or(raw)
        .trim();
    if try_open_artifact(ws, raw, window, cx) {
        return;
    }
    let name = display_name(&item.label, raw);
    if raw
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:image/"))
    {
        if let Some(decoded) = media_fetch::decode_data_image(raw) {
            let entry = Entry {
                name: name.clone(),
                path: name,
                is_dir: false,
            };
            open(ws, Tool::Files, window, cx);
            files::show_image_bytes(ws, entry, &decoded.mime, decoded.bytes.to_vec(), cx);
        } else {
            open_held(
                ws,
                name,
                raw.to_owned(),
                s::PREVIEW_UNAVAILABLE,
                s::DESKTOP_IMAGE_PREVIEW_FAILED,
                window,
                cx,
            );
        }
        return;
    }
    let sid = ws.workspace.active_session_id.as_deref().unwrap_or("");
    if otg::is_remote_session(&ws.workspace.sidebar, sid) {
        open_held(
            ws,
            name,
            raw.to_owned(),
            s::PREVIEW_UNAVAILABLE,
            s::FILE_MENU_REVEAL_UNAVAILABLE,
            window,
            cx,
        );
        return;
    }
    let connected = ws.is_live_mode() && ws.connection_mode == ConnectionMode::Connected;
    if item.kind == ArtifactKind::Image
        && !connected
        && let Some(cached) = image_lightbox::resolve_cached_image(
            &ws.workspace.transcript,
            &item.id,
            (!raw.is_empty()).then_some(raw),
        )
        .or_else(|| {
            image_lightbox::resolve_cached_image(&ws.workspace.transcript, &item.label, None)
        })
    {
        let (mime, bytes) = (mime_of(cached.format), Arc::clone(&cached.bytes));
        let entry = Entry {
            name: name.clone(),
            path: raw.to_owned(),
            is_dir: false,
        };
        open(ws, Tool::Files, window, cx);
        files::show_image_bytes(ws, entry, mime, bytes.to_vec(), cx);
        return;
    }
    let cwd = otg::resolve_session_terminal_target(ws, sid, cx)
        .cwd
        .or_else(|| ws.shell.status_bar.cwd.clone());
    let Some(resolved) = resolve_target_path(raw, cwd.as_deref()) else {
        open_held(
            ws,
            name,
            raw.to_owned(),
            s::PREVIEW_MISSING_TITLE,
            s::PREVIEW_MISSING_TARGET,
            window,
            cx,
        );
        return;
    };
    let entry = Entry {
        name: display_name(&item.label, &resolved),
        path: resolved,
        is_dir: false,
    };
    open(ws, Tool::Files, window, cx);
    files::open_preview(ws, entry, cx);
}
