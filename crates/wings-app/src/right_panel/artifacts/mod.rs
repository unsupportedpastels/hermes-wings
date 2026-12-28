//! Artifacts of the chat, one tab each (`app/chat/right-rail/preview-artifact.tsx`).
//!
//! A tab names its artifact; the content is read from the transcript, so an open tab follows the
//! versions the agent adds. Tabs return with their chat but are not saved to disk.

pub(crate) mod view;

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{ClipboardItem, Task, UniformListScrollHandle, Window};
use serde_json::Value;
use wings_i18n::generated::strings as s;
use wings_transcript::artifact::{Artifact, ArtifactKind, download_name};
use wings_transcript::{TranscriptSelection, selection_panel};

use super::{Cx, Tool, Ws, state, warn};
use crate::inline_preview_glue::artifact::{self as live_page, LiveArtifact};
use crate::live_bridge::{parse_save_prompt_target, run_off_thread};
use crate::prefs;
use crate::upstream::bridge_ops::themes::atomic_write_0600;

/// Most chats whose tabs are kept (`store/artifacts.ts` `MAX_SESSIONS`).
const MAX_CHATS: usize = 40;
const COPIED_FOR: Duration = Duration::from_millis(1_500);
/// Pages written for the system browser; older ones are removed.
const MAX_PAGES: usize = 20;

/// One open artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Tab {
    slug: String,
    /// Kept for a tab whose artifact has left the chat.
    title: String,
    /// The version the user picked; the newest when `None`.
    picked: Option<Arc<str>>,
    /// The user asked for the source instead of the live page.
    source: bool,
}

/// The artifact tabs of one chat.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Open {
    tabs: Vec<Tab>,
    front: usize,
}

#[derive(Default)]
pub(crate) struct ArtifactsState {
    open: Open,
    /// Tabs of the chats that are not shown.
    others: HashMap<String, Open>,
    /// A document no web view could be made for: its source is shown.
    failed: Option<Arc<str>>,
    copied: Option<Task<()>>,
    lines: view::LineCache,
    /// Reused transcript selection for the artifact source view.
    selection: TranscriptSelection,
    /// Scroll handle shared by `uniform_list` and drag-edge auto-scroll.
    scroll: UniformListScrollHandle,
}

impl ArtifactsState {
    pub(super) fn has_menu(&self) -> bool {
        self.selection.has_context_menu()
    }
    pub(super) fn dismiss_menus(&mut self) -> bool {
        self.selection.dismiss_context_menu()
    }
    pub(super) fn dismiss_selection(&self) -> bool {
        selection_panel::dismiss(&self.selection)
    }
    pub(super) fn is_empty(&self) -> bool {
        self.open.tabs.is_empty()
    }
    pub(super) fn front(&self) -> usize {
        self.open.front
    }
    pub(super) fn select(&mut self, at: usize) {
        let next = at.min(self.open.tabs.len().saturating_sub(1));
        if self.open.front != next {
            let _ = self.selection.clear();
            self.open.front = next;
        }
    }
    pub(super) fn titles(&self) -> impl Iterator<Item = &str> {
        self.open.tabs.iter().map(|tab| tab.title.as_str())
    }
    /// Puts the tabs of chat `from` away and brings back those of `to`.
    pub(super) fn swap(&mut self, from: Option<String>, to: &str) {
        let _ = self.selection.clear();
        let open = self.others.remove(to).unwrap_or_default();
        let was = std::mem::replace(&mut self.open, open);
        if let Some(from) = from.filter(|_| !was.tabs.is_empty()) {
            if self.others.len() >= MAX_CHATS {
                self.others.clear();
            }
            self.others.insert(from, was);
        }
    }
    pub(super) fn clear(&mut self) {
        self.open = Open::default();
        self.failed = None;
        self.lines.take();
        let _ = self.selection.clear();
    }
    fn tab(&self) -> Option<&Tab> {
        self.open.tabs.get(self.open.front)
    }
    /// Forgets the tab at `at`, returning `true` when it was the last one.
    fn remove(&mut self, at: usize) -> bool {
        let open = &mut self.open;
        if at < open.tabs.len() {
            open.tabs.remove(at);
            let _ = self.selection.clear();
        }
        if open.front > at || open.front >= open.tabs.len() {
            open.front = open.front.saturating_sub(1);
        }
        open.tabs.is_empty()
    }
}

/// The artifact in front and the index of the version on show.
fn shown(ws: &Ws) -> Option<(&Tab, &Artifact, usize)> {
    let tab = ws.browser_pane.tools.artifacts.tab()?;
    let artifact = ws.workspace.transcript.artifacts.get(&tab.slug)?;
    let newest = artifact.versions.len().checked_sub(1)?;
    let picked = tab.picked.as_ref();
    let at = picked.and_then(|p| artifact.versions.iter().position(|v| v == p));
    Some((tab, artifact, at.unwrap_or(newest)))
}

/// Returns `Some((artifact, version_index))` when the front artifact tab is showing source
/// rather than a live rendered webview.
fn shown_source(ws: &Ws) -> Option<(&Artifact, usize)> {
    let (tab, artifact, at) = shown(ws)?;
    let runs = live_page::can_show(artifact.kind)
        && ws.browser_pane.tools.artifacts.failed.as_ref() != Some(&artifact.versions[at]);
    (!runs || tab.source).then_some((artifact, at))
}

pub(super) fn selected_text(ws: &Ws) -> String {
    let Some((artifact, at)) = shown_source(ws) else {
        return String::new();
    };
    let artifacts = &ws.browser_pane.tools.artifacts;
    let doc = view::doc_of(&artifacts.lines, artifact, at);
    selection_panel::selected_text(&artifacts.selection, doc.lines.len(), |i| {
        doc.lines[i].as_ref()
    })
}

pub(super) fn select_all_text(ws: &Ws) -> (bool, bool) {
    let Some((artifact, at)) = shown_source(ws) else {
        return (false, false);
    };
    let sel = &ws.browser_pane.tools.artifacts.selection;
    let changed = selection_panel::select_all(sel, artifact.versions[at].to_string());
    (changed, sel.has_selection())
}

/// Opens the version `content` of the artifact `slug` in its own tab.
pub(crate) fn open(
    ws: &mut Ws,
    slug: String,
    content: Arc<str>,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    super::follow_scope(ws, cx);
    let Some(artifact) = ws.workspace.transcript.artifacts.get(&slug) else {
        return;
    };
    let title = artifact.title.clone();
    // The newest version stays the newest one when another is added.
    let newest = artifact.versions.last() == Some(&content);
    let picked = (!newest).then_some(content);
    let artifacts = &mut state(ws).artifacts;
    let open = &mut artifacts.open;
    match open.tabs.iter().position(|tab| tab.slug == slug) {
        Some(at) => {
            open.front = at;
            (open.tabs[at].picked, open.tabs[at].title) = (picked, title);
        }
        None => {
            open.front = open.tabs.len();
            open.tabs.push(Tab {
                slug,
                title,
                picked,
                source: false,
            });
        }
    }
    let _ = artifacts.selection.clear();
    super::open(ws, Tool::Artifact, window, cx);
}

/// Closes the tab at `at`.
pub(super) fn close(ws: &mut Ws, at: usize, window: &mut Window, cx: &mut Cx<'_>) {
    if state(ws).artifacts.remove(at) {
        super::close(ws, Tool::Artifact, window, cx);
    }
    cx.notify();
}

/// Runs the version on show while its tab is in front, and stops it otherwise.
pub(super) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let front = ws.browser_pane.tools.front() == Some(Tool::Artifact);
    let wanted = shown(ws).filter(|_| front).and_then(|(tab, artifact, at)| {
        let content = &artifact.versions[at];
        let failed = ws.browser_pane.tools.artifacts.failed.as_ref() == Some(content);
        (!tab.source && !failed && live_page::can_show(artifact.kind)).then(|| LiveArtifact {
            kind: artifact.kind,
            title: artifact.title.clone(),
            content: content.clone(),
        })
    });
    let titles = &ws.workspace.transcript.artifacts;
    for tab in &mut ws.browser_pane.tools.artifacts.open.tabs {
        if let Some(artifact) = titles.get(&tab.slug).filter(|a| a.title != tab.title) {
            tab.title.clone_from(&artifact.title);
        }
    }
    let Some(live) = wanted else {
        if live_page::is_shown(ws) {
            ws.inline_preview.evict();
        }
        return;
    };
    // The slot holds one page. A widget opened from the chat has it until it is closed.
    ws.sync_inline_preview_scope(cx);
    if ws.is_inline_preview_open() || live_page::is_showing(ws, &live) {
        return;
    }
    let content = live.content.clone();
    live_page::mount(ws, live, window, cx);
    if !live_page::is_shown(ws) {
        state(ws).artifacts.failed = Some(content);
    }
}

fn set_source(ws: &mut Ws, source: bool, cx: &mut Cx<'_>) {
    let artifacts = &mut state(ws).artifacts;
    let front = artifacts.open.front;
    if let Some(tab) = artifacts.open.tabs.get_mut(front) {
        tab.source = source;
        artifacts.failed = None;
        let _ = artifacts.selection.clear();
        cx.notify();
    }
}

/// Shows version `at` of the artifact in front.
fn step(ws: &mut Ws, at: usize, cx: &mut Cx<'_>) {
    let Some(versions) = shown(ws).map(|(_, artifact, _)| &artifact.versions) else {
        return;
    };
    let picked = versions
        .get(at)
        .filter(|_| at + 1 < versions.len())
        .cloned();
    let artifacts = &mut state(ws).artifacts;
    let open = &mut artifacts.open;
    if let Some(tab) = open.tabs.get_mut(open.front) {
        tab.picked = picked;
        let _ = artifacts.selection.clear();
        cx.notify();
    }
}

fn copy(ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some(text) = shown(ws).map(|(_, a, at)| a.versions[at].to_string()) else {
        return;
    };
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    state(ws).artifacts.copied = Some(cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(COPIED_FOR).await;
        let _ = weak.update(cx, |ws, cx| {
            state(ws).artifacts.copied = None;
            cx.notify();
        });
    }));
    cx.notify();
}

fn download(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let Some((name, content)) =
        shown(ws).map(|(_, a, at)| (download_name(a), a.versions[at].clone()))
    else {
        return;
    };
    let (dir, _) = parse_save_prompt_target(&Value::Null);
    let picked = cx.prompt_for_new_path(&dir, Some(&name));
    cx.spawn_in(window, async move |weak, cx| {
        let saved = match picked.await {
            Ok(Ok(Some(dest))) => run_off_thread("wings-save-artifact", move || {
                atomic_write_0600(&dest, content.as_bytes()).map_err(|e| e.to_string())
            })
            .await
            .unwrap_or_else(|| Err(String::new())),
            Ok(Err(e)) => Err(e.to_string()),
            // Dismissed dialog.
            _ => return,
        };
        if let Err(e) = saved {
            let title = s::SETTINGS_CUSTOM_ENDPOINTS_SAVE_FAILED;
            let _ = weak.update(cx, |ws, cx| warn(ws, title, Some(&e), cx));
        }
    })
    .detach();
}

fn pages_dir() -> Option<PathBuf> {
    Some(prefs::default_path()?.parent()?.join("artifact-pages"))
}

/// Writes `html` into `dir` and removes the oldest pages written before.
fn write_page(dir: &Path, html: &str) -> Result<PathBuf, String> {
    let fail = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(dir).map_err(fail)?;
    let mut old: Vec<_> = std::fs::read_dir(dir)
        .map_err(fail)?
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            name.to_str()
                .is_some_and(|n| n.starts_with("artifact-") && n.ends_with(".html"))
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    old.sort();
    let extra = (old.len() + 1).saturating_sub(MAX_PAGES);
    for (_, path) in old.into_iter().take(extra) {
        let _ = std::fs::remove_file(path);
    }
    let mut hash = DefaultHasher::new();
    html.hash(&mut hash);
    let path = dir.join(format!("artifact-{:016x}.html", hash.finish()));
    atomic_write_0600(&path, html.as_bytes()).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Opens the page on show in the system browser, from a file only this user can read.
fn open_in_browser(ws: &mut Ws, cx: &mut Cx<'_>) {
    let page = shown(ws).filter(|(_, a, _)| a.kind == ArtifactKind::Html);
    let Some(html) = page.map(|(_, a, at)| wings_webview::compose_artifact_html(&a.versions[at]))
    else {
        return;
    };
    cx.spawn(async move |weak, cx| {
        let job = move || {
            let dir = pages_dir().ok_or_else(String::new)?;
            write_page(&dir, &html)
        };
        let written = run_off_thread("wings-open-artifact", job).await;
        let _ = weak.update(cx, |ws, cx| match written {
            Some(Ok(path)) => cx.open_with_system(&path),
            other => {
                let why = other.and_then(Result::err);
                let title = s::ARTIFACT_PREVIEW_OPEN_IN_BROWSER_FAILED;
                warn(ws, title, why.as_deref(), cx);
            }
        });
    })
    .detach();
}

#[cfg(test)]
#[path = "tests.rs"]
pub(crate) mod tests;
