//! Displayed-view-bound live attachment chip mapping, error polling, and removal.

use std::path::Path;

use gpui::{App, BorrowAppContext, Context, Window};
use wings_composer::attachments::{AttachmentUploadState, set_attachment_upload_state};
use wings_composer::model::AttachmentChip;
use wings_protocol::core::attachments::Local;
use wings_transcript::model::{AttachmentImage, AttachmentImageFormat};

use super::thumbs;
use crate::globals::ProtocolClientGlobal;
use crate::live_client::helpers::{displayed_tab, focus_displayed_view_guard, restore_view_guard};
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace_actions::session_actions::image_lightbox;
use crate::workspace_mutations::guess_mime_for_path;

/// Converts protocol `files` into composer attachment chips keyed by `Local::id`.
pub(crate) fn attachment_chips_from(
    files: &[Local],
    guess_mime: fn(&Path) -> &'static str,
) -> Vec<AttachmentChip> {
    files
        .iter()
        .map(|f| AttachmentChip {
            id: thumbs::live_chip_id(f.id()),
            label: super::text::label(&f.name, f.size).unwrap_or_else(|| f.name.clone()),
            is_image: f.kind_str() == "image",
            size_bytes: f.size as u64,
            mime: guess_mime(Path::new(&f.name)).to_owned(),
        })
        .collect()
}

/// Syncs live upload states (`Idle` / `Uploading` / `Error`) for the displayed view's chips.
pub(crate) fn sync_upload_states(ws: &WingsWorkspace, cx: &App) -> bool {
    let displayed = displayed_view_id(ws);
    let Some(mut changed) = cx
        .try_global::<ProtocolClientGlobal>()
        .and_then(|g| displayed_tab(&g.0, displayed))
        .map(|t| {
            let mut dirty = false;
            for f in t.edit_files() {
                let id = thumbs::live_chip_id(f.id());
                let state = if let Some(err) = &f.upload_error {
                    AttachmentUploadState::Error(err.clone())
                } else if t.files.is_item_uploading(f) {
                    AttachmentUploadState::Uploading
                } else {
                    AttachmentUploadState::Idle
                };
                dirty |= set_attachment_upload_state(&id, state);
            }
            dirty
        })
    else {
        return false;
    };
    if let Some(g) = cx.try_global::<ProtocolClientGlobal>()
        && let Some(t) = displayed_tab(&g.0, displayed)
    {
        for chip in &ws.workspace.composer.attachments {
            if !t
                .edit_files()
                .iter()
                .any(|f| thumbs::live_chip_id(f.id()) == chip.id)
            {
                changed |= set_attachment_upload_state(&chip.id, AttachmentUploadState::Idle);
            }
        }
    }
    changed
}

/// Drains pending per-file upload failure notices for the window's displayed view.
pub(crate) fn take_displayed_upload_notices(
    ws: &WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> Vec<String> {
    let displayed = displayed_view_id(ws);
    let Some(g) = cx.try_global::<ProtocolClientGlobal>() else {
        return Vec::new();
    };
    let has = displayed_tab(&g.0, displayed).is_some();
    if !has {
        return Vec::new();
    }
    cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        let Some((idx, prev)) = focus_displayed_view_guard(&mut g.0, displayed) else {
            return Vec::new();
        };
        let notices = g.0.tabs[idx].files.take_upload_notices();
        restore_view_guard(&mut g.0, prev);
        notices
    })
}

/// Shows a staged attachment: a picture large, anything else in the Files panel.
pub(crate) fn preview(
    ws: &mut WingsWorkspace,
    id: &str,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(window) = window else {
        return;
    };
    let file = cx.try_global::<ProtocolClientGlobal>().and_then(|g| {
        let tab = displayed_tab(&g.0, displayed_view_id(ws))?;
        let item = tab
            .edit_files()
            .iter()
            .find(|f| thumbs::live_chip_id(f.id()) == id)?;
        let mime = guess_mime_for_path(Path::new(&item.name));
        let format = AttachmentImageFormat::from_mime(mime);
        Some((item.name.clone(), item.bytes(), format))
    });
    let Some((name, bytes, format)) = file else {
        return;
    };
    match format {
        Some(format) => {
            let image = AttachmentImage {
                format,
                bytes: bytes.into(),
            };
            image_lightbox::open_draft(ws, id, &name, image, window, cx);
        }
        None => crate::right_panel::preview_draft(ws, name, &bytes, window, cx),
    }
}

/// Removes a staged live attachment on the window's displayed view and reconciles
/// any promoted failed submission before restoring `client.selected`.
pub(crate) fn remove_live_attachment(
    ws: &mut WingsWorkspace,
    id: &str,
    cx: &mut Context<WingsWorkspace>,
) {
    let displayed = displayed_view_id(ws);
    let Some(i) = cx
        .try_global::<ProtocolClientGlobal>()
        .and_then(|g| displayed_tab(&g.0, displayed))
        .and_then(|t| {
            t.edit_files()
                .iter()
                .position(|f| thumbs::live_chip_id(f.id()) == id)
        })
    else {
        return;
    };
    let Some(prev) = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        let (_, prev) = focus_displayed_view_guard(&mut g.0, displayed)?;
        g.0.remove_file(i);
        Some(prev)
    }) else {
        return;
    };
    ws.project_client_now(cx);
    crate::workspace_actions::reply_glue::sync_active(ws, cx);
    if prev.is_some() {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| restore_view_guard(&mut g.0, prev));
    }
    cx.notify();
}

/// Takes and returns the pending file error for the window's displayed view, if any.
pub(crate) fn take_displayed_file_issue(
    ws: &WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> Option<String> {
    let displayed = displayed_view_id(ws);
    let msg = cx
        .try_global::<ProtocolClientGlobal>()
        .and_then(|g| displayed_tab(&g.0, displayed))
        .and_then(|t| t.files.issue().map(str::to_owned))?;
    cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        if let Some((_, prev)) = focus_displayed_view_guard(&mut g.0, displayed) {
            g.0.dismiss_file_error();
            restore_view_guard(&mut g.0, prev);
        }
    });
    Some(msg)
}

#[cfg(test)]
#[path = "attachment_tray_tests.rs"]
mod attachment_tray_tests;
