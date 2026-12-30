//! Editing a previewed file.
//!
//! A save writes only over the text the user started from. Anything else found on disk is somebody
//! else's work, such as an agent's, and is replaced only after the user has said so.

use std::path::Path;

use gpui::{AppContext, Entity, Focusable, Subscription, Window};
use wings_composer::code_editor::{CodeEditor, CodeEditorEvent};
use wings_i18n::files as copy;
use wings_i18n::generated::strings as s;
use wings_i18n::text;
use wings_platform::safe_save::{self, Saved};
use wings_protocol::http_proxy::MAX_TEXT_SAVE_BYTES;
use wings_transcript::file_colors::CodeColors;
use wings_webview::policy::{FileScopeContext, sensitive_file_block_reason};

use super::super::confirm::{self, Action};
use super::super::{Cx, Tool, Ws, close as close_tool, focus_handle, in_window, is_local, state};
use super::api::{self, Entry, Preview};
use super::doc::Doc;
use super::lines::top_line;
use super::preview::{self, Content, Shown};
use super::{folder_of, freshness};
use crate::live_rest_ext::{RestError, RestTarget, write_fs_text};

/// What the file holds when it is not the text the user started from.
#[derive(Clone, Debug)]
pub(super) enum Disk {
    Text(Doc),
    /// No longer text, or too large to compare.
    Other,
}

/// An open editor.
pub(super) struct Edit {
    id: u64,
    pub(super) editor: Entity<CodeEditor>,
    /// The text on disk the edits are based on.
    baseline: Doc,
    pub(super) dirty: bool,
    pub(super) saving: bool,
    /// The file changed underneath, and the user has not decided yet.
    pub(super) conflict: Option<Disk>,
    pub(super) error: Option<String>,
    _events: Subscription,
}

impl Edit {
    pub(super) fn wraps(&self) -> bool {
        self.baseline.wraps()
    }
}

/// Where the user goes once edits are given up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Leave {
    /// Back to the preview.
    Editor,
    /// Back to the tree.
    Preview,
    /// Closes the Files tab.
    Tool,
    /// To another file.
    File(Entry),
    /// To a place in the tree.
    Tree(String),
    /// Hides a file opened from its card.
    Delivery,
}

/// How a save ended.
#[derive(Debug)]
enum Outcome {
    /// On disk, with what tells whether it changes again.
    Saved(Doc, Option<String>),
    /// Nothing was written over; this is what the file holds.
    Changed(Disk),
    /// Not saved, and why.
    Refused(String),
    /// The machine did not say.
    Unconfirmed,
}

/// Whether the shown file can be edited.
pub(super) fn is_offered(shown: &Shown) -> bool {
    let whole = matches!(&shown.content, Content::Text { doc, truncated: false }
        if doc.is_editable() && doc.text().len() <= MAX_TEXT_SAVE_BYTES);
    whole && !shown.draft && !shown.anyway && shown.edit.is_none()
}

pub(super) fn begin(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let theme = crate::secondary_fallback::resolve_theme_with_skin(ws.theme, &ws.skin);
    let files = &mut state(ws).files;
    files.edits += 1;
    files.export = None;
    let id = files.edits;
    let Some(shown) = files.preview.as_mut().filter(|p| is_offered(p)) else {
        return;
    };
    let line = if shown.shows_source() {
        shown
            .pick
            .map_or_else(|| top_line(&shown.scroll), |p| p.first())
    } else {
        0
    };
    let Content::Text { doc, .. } = &shown.content else {
        return;
    };
    let baseline = doc.clone();
    let ext = shown.entry.path.rsplit_once('.');
    let colored_as = ext
        .filter(|_| doc.is_colored())
        .map(|(_, e)| e.to_lowercase());
    let editor = cx.new(|cx| {
        let mut editor = CodeEditor::new(baseline.text(), theme, window, cx);
        editor.show_line(line);
        if let Some(ext) = colored_as {
            editor.set_colors(move |text, theme| {
                let colors = CodeColors::scan(text, &ext)?;
                Some(colors.within(0..text.len(), theme))
            });
        }
        editor
    });
    let events = cx.subscribe(&editor, move |ws, editor, event, cx| match event {
        CodeEditorEvent::Changed => {
            if let Some(edit) = find(ws, id).and_then(|p| p.edit.as_mut()) {
                let dirty = !editor.read(cx).is_text(edit.baseline.text());
                if std::mem::replace(&mut edit.dirty, dirty) != dirty {
                    cx.notify();
                }
            }
        }
        CodeEditorEvent::Save => save(ws, false, cx),
        CodeEditorEvent::Cancel => leave(ws, Leave::Editor, cx),
    });
    window.focus(&editor.focus_handle(cx), cx);
    shown.pick = None;
    shown.edit = Some(Edit {
        id,
        editor,
        baseline,
        dirty: false,
        saving: false,
        conflict: None,
        error: None,
        _events: events,
    });
    cx.notify();
}

/// The file being edited as `id`, on screen or put aside with its chat.
fn find(ws: &mut Ws, id: u64) -> Option<&mut Shown> {
    let panel = state(ws);
    let kept = panel.drafts.values_mut();
    let mut all = panel.files.preview.iter_mut().chain(kept);
    all.find(|p| p.edit.as_ref().is_some_and(|e| e.id == id))
}

/// Whether the file on screen has edits that are not saved.
pub(crate) fn is_dirty(ws: &Ws) -> bool {
    let shown = ws.browser_pane.tools.files.preview.as_ref();
    shown.is_some_and(|p| p.edit.as_ref().is_some_and(|e| e.dirty))
}

/// Names of the files with edits that are not saved, those of other chats included.
pub(crate) fn unsaved(ws: &Ws) -> Vec<String> {
    let panel = &ws.browser_pane.tools;
    let all = panel.files.preview.iter().chain(panel.drafts.values());
    all.filter(|p| p.edit.as_ref().is_some_and(|e| e.dirty))
        .map(|p| p.entry.label())
        .collect()
}

/// Goes where `to` says, asking first when edits would be lost.
pub(crate) fn leave(ws: &mut Ws, to: Leave, cx: &mut Cx<'_>) {
    if is_dirty(ws) {
        let shown = ws.browser_pane.tools.files.preview.as_ref();
        let name = shown.map(|p| p.entry.label()).unwrap_or_default();
        confirm::ask_from_anywhere(Action::DropEdits { to, name }, cx);
    } else {
        drop_edits(ws, to, cx);
    }
}

/// Gives the edits up and goes on.
pub(crate) fn drop_edits(ws: &mut Ws, to: Leave, cx: &mut Cx<'_>) {
    close_editor(ws, cx);
    cx.notify();
    match to {
        Leave::Editor => {
            // The file may have changed while it was edited.
            preview::check(ws, cx);
        }
        Leave::Preview => preview::close(ws, cx),
        Leave::Tool => in_window(cx, |ws, window, cx| {
            close_tool(ws, Tool::Files, window, cx);
        }),
        Leave::File(entry) => super::open_preview(ws, entry, cx),
        Leave::Tree(path) => super::show_in_tree(ws, &path, cx),
        Leave::Delivery => in_window(cx, super::card::hide),
    }
}

/// Closes the editor on screen. The panel takes the keyboard over if the editor had it.
fn close_editor(ws: &mut Ws, cx: &mut Cx<'_>) {
    let shown = state(ws).files.preview.as_mut();
    let Some(shown) = shown else { return };
    let Some(edit) = shown.edit.take() else {
        return;
    };
    if edit.conflict.is_some() {
        // The preview still holds the text from before the change, whose stamp is already known.
        shown.stamp = None;
    }
    let (from, panel) = (edit.editor.focus_handle(cx), focus_handle(ws, cx));
    in_window(cx, move |_, window, cx| {
        if from.is_focused(window) {
            window.focus(&panel, cx);
        }
    });
    super::markdown::sync(ws, None, cx);
}

/// Throws the edits away and shows the file as it is now.
pub(super) fn discard(ws: &mut Ws, _: &mut Window, cx: &mut Cx<'_>) {
    drop_edits(ws, Leave::Editor, cx);
}

/// Compares what was just read with an open editor. Returns the reading when there is none.
pub(super) fn notice(shown: &mut Shown, read: api::Loaded, cx: &mut Cx<'_>) -> Option<api::Loaded> {
    let Some(edit) = shown.edit.as_mut() else {
        return Some(read);
    };
    if edit.saving {
        // The save looks at the file itself.
        return None;
    }
    let disk = match read.preview {
        Ok(Preview::Text { doc, .. }) => Disk::Text(doc),
        // A file that cannot be read now, or is gone, takes nothing away from the edits.
        Err(_) | Ok(Preview::Missing) => return None,
        Ok(_) => Disk::Other,
    };
    shown.stamp = read.stamp;
    match disk {
        Disk::Text(doc) if doc.text() == edit.baseline.text() => {
            edit.conflict = None;
            // A new language hint can change wrapping without changing a byte.
            if doc.wraps() != edit.wraps() {
                edit.baseline = doc.clone();
                shown.content = Content::Text {
                    doc,
                    truncated: false,
                };
                super::find::refresh(shown);
            }
        }
        Disk::Text(doc) if !edit.dirty => {
            // Nothing typed yet, so the editor follows the file.
            edit.editor
                .update(cx, |e, cx| e.replace_all(doc.text(), cx));
            (edit.baseline, edit.dirty) = (doc.clone(), false);
            let truncated = false;
            shown.content = Content::Text { doc, truncated };
            super::find::refresh(shown);
        }
        disk => edit.conflict = Some(disk),
    }
    None
}

/// Saves the edits. While the file is known to hold somebody else's text, only `overwrite` does.
pub(super) fn save(ws: &mut Ws, overwrite: bool, cx: &mut Cx<'_>) {
    let local = is_local(ws);
    let scope = ws.browser_pane.tools.scope().cloned();
    let target = scope.and_then(|c| c.target(ws, cx));
    let Some(shown) = state(ws).files.preview.as_mut() else {
        return;
    };
    let entry = shown.entry.clone();
    let Some(edit) = shown.edit.as_mut().filter(|e| !e.saving) else {
        return;
    };
    cx.notify();
    if !edit.dirty && !overwrite {
        return drop_edits(ws, Leave::Editor, cx);
    }
    let expected = match (&edit.conflict, overwrite) {
        (Some(_), false) => return,
        (Some(Disk::Text(seen)), true) => Some(seen.clone()),
        (Some(Disk::Other), true) => None,
        (None, _) => Some(edit.baseline.clone()),
    };
    let content = edit.editor.read(cx).text();
    let (id, written) = (edit.id, content.clone());
    let wraps = edit.wraps();
    let sent = target.and_then(|t| {
        let work =
            move |t: &RestTarget| store(t, &entry, local, expected.as_ref(), &content, wraps);
        t.spawn_blocking("wings-save-file", work).ok()
    });
    let Some(sent) = sent else {
        edit.error = Some(super::super::view::OFFLINE.to_owned());
        return;
    };
    (edit.saving, edit.error) = (true, None);
    // The answer belongs to this editor, whatever chat is on screen when it comes.
    cx.spawn(async move |weak, cx| {
        let outcome = sent.recv().await.unwrap_or(Outcome::Unconfirmed);
        let _ = weak.update(cx, |ws, cx| finish(ws, id, outcome, &written, cx));
    })
    .detach();
}

fn finish(ws: &mut Ws, id: u64, outcome: Outcome, written: &str, cx: &mut Cx<'_>) {
    cx.notify();
    let Some(shown) = find(ws, id) else { return };
    let Some(edit) = shown.edit.as_mut() else {
        return;
    };
    edit.saving = false;
    match outcome {
        Outcome::Saved(doc, stamp) => {
            (edit.baseline, edit.conflict) = (doc.clone(), None);
            // What was typed during the save is not on disk yet.
            edit.dirty = !edit.editor.read(cx).is_text(written);
            let done = !edit.dirty;
            let truncated = false;
            (shown.stamp, shown.content) = (stamp, Content::Text { doc, truncated });
            super::find::refresh(shown);
            let path = shown.entry.path.clone();
            let here = find_path(ws).as_ref() == Some(&path);
            if done && here {
                close_editor(ws, cx);
            } else if done {
                // Put aside with a chat that is not on screen; nothing is left to keep.
                state(ws)
                    .drafts
                    .retain(|_, p| p.edit.as_ref().is_none_or(|e| e.id != id));
            }
            if here {
                freshness::changed(ws, &folder_of(&path), cx);
            }
        }
        Outcome::Changed(disk) => edit.conflict = Some(disk),
        Outcome::Refused(e) => edit.error = Some(text("preview.saveFailed", &[("message", &e)])),
        Outcome::Unconfirmed => edit.error = Some(copy::SAVE_UNCONFIRMED.to_owned()),
    }
}

fn find_path(ws: &Ws) -> Option<String> {
    let shown = ws.browser_pane.tools.files.preview.as_ref();
    shown.map(|p| p.entry.path.clone())
}

/// Reads what the file holds after it was found changed.
fn look(target: &RestTarget, path: &str) -> Outcome {
    match api::read_text(target, path, false) {
        Ok(Preview::Text { doc, .. }) => Outcome::Changed(Disk::Text(doc)),
        Ok(_) => Outcome::Changed(Disk::Other),
        Err(e) => Outcome::Refused(e),
    }
}

/// Writes `text` over `expected`, or over anything without it. Runs on a worker thread.
fn store(
    target: &RestTarget,
    entry: &Entry,
    local: bool,
    expected: Option<&Doc>,
    text: &str,
    wraps: bool,
) -> Outcome {
    // Overwrite may have a newer hint than the editor; the preflight read
    // may in turn supersede it. A real readback always stands on its own.
    let mut wraps = expected.map_or(wraps, |doc| doc.wraps_or(wraps));
    if local && let Some(done) = store_here(target, entry, expected, text, wraps) {
        return done;
    }
    let path = &entry.path;
    // The gateway writes over whatever is there, so look first.
    match api::read_text(target, path, false) {
        Ok(Preview::Text { doc, .. }) => {
            if expected.is_some_and(|e| e.text() != doc.text()) {
                return Outcome::Changed(Disk::Text(doc));
            }
            wraps = doc.wraps_or(wraps);
        }
        // A deleted file is made again.
        Ok(Preview::Missing) => {}
        Ok(_) if expected.is_some() => return Outcome::Changed(Disk::Other),
        Ok(_) => {}
        Err(e) => return Outcome::Refused(e),
    }
    let error = match write_fs_text(target, path, text, None) {
        Ok(_) => None,
        Err(e @ RestError::InvalidInput(_)) => return Outcome::Refused(e.to_string()),
        Err(e) if e.status().is_some_and(|s| s < 500) => return Outcome::Refused(e.to_string()),
        Err(e) => Some(e.to_string()),
    };
    // Asked before the text, so a later change is noticed.
    let stamp = api::stamp(target, path);
    match (api::read_text(target, path, false), error) {
        (Ok(Preview::Text { doc, .. }), _) if doc.text() == text => Outcome::Saved(doc, stamp),
        (Ok(Preview::Text { doc, .. }), Some(e))
            if expected.is_some_and(|x| x.text() == doc.text()) =>
        {
            Outcome::Refused(e)
        }
        // Somebody wrote the file right after.
        (Ok(Preview::Text { doc, .. }), _) => Outcome::Changed(Disk::Text(doc)),
        (_, None) => Outcome::Saved(Doc::saved(text, path, wraps), None),
        (_, Some(_)) => Outcome::Unconfirmed,
    }
}

/// Saves a file of this computer in one step that also catches a write in the last moment. `None`
/// when the file is not certainly the gateway's, or this disk cannot do it.
fn store_here(
    target: &RestTarget,
    entry: &Entry,
    expected: Option<&Doc>,
    text: &str,
    wraps: bool,
) -> Option<Outcome> {
    let path = Path::new(&entry.path);
    if !api::is_same_local_entry(target, entry) {
        return None;
    }
    let real = std::fs::canonicalize(path).ok()?;
    let guard = FileScopeContext::default();
    let blocked = |p: &Path| sensitive_file_block_reason(&p.to_string_lossy(), &guard);
    if let Some(reason) = blocked(path).or_else(|| blocked(&real)) {
        return Some(Outcome::Refused(reason));
    }
    let now;
    let expected = match expected {
        Some(doc) => doc.text().as_bytes(),
        None => {
            now = std::fs::read(&real).ok()?;
            &now
        }
    };
    match safe_save::replace_text(path, expected, text.as_bytes()) {
        Ok(Saved::Written) => {
            let stamp = api::stamp(target, &entry.path);
            Some(Outcome::Saved(Doc::saved(text, &entry.path, wraps), stamp))
        }
        Ok(Saved::Changed) => Some(look(target, &entry.path)),
        // A disk without a way to swap two files.
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => None,
        Err(e) if e.raw_os_error().is_some_and(is_no_swap) => None,
        Err(e) => Some(Outcome::Refused(e.to_string())),
    }
}

/// `EINVAL`, `ENOSYS`, and `ENOTSUP` on Linux and macOS.
fn is_no_swap(code: i32) -> bool {
    cfg!(unix) && matches!(code, 22 | 38 | 45 | 78 | 95)
}

/// The words of the button that gives the edits up.
pub(crate) const DISCARD_LABEL: &str = s::REDESIGN_AGENT_OVERVIEW_DISCARD_CHANGES;

#[cfg(test)]
pub(crate) fn open_dirty_for_test(ws: &mut Ws, path: &str, window: &mut Window, cx: &mut Cx<'_>) {
    super::preview::show_text_for_test(ws, path, "base", cx);
    begin(ws, window, cx);
    if let Some(edit) = state(ws)
        .files
        .preview
        .as_mut()
        .and_then(|p| p.edit.as_mut())
    {
        edit.dirty = true;
    }
}

#[cfg(test)]
#[path = "edit_wrap_tests.rs"]
mod wrap_tests;

#[cfg(test)]
#[path = "edit_hint_tests.rs"]
mod hint_tests;
