//! Files tool: browse, search, preview, rename, reveal, delete, download, and attach the files of
//! the chat's workspace.

pub(crate) mod api;
pub(crate) mod doc;
pub(crate) mod drag;
pub(crate) mod edit;
mod edit_view;
pub(crate) mod export;
pub(crate) mod find;
pub(super) mod ignore;
pub(super) mod keys;
mod lines;
mod markdown;
pub(super) mod markdown_links;
pub(crate) mod menu;
mod notice;
mod preview;
mod tree;
pub(super) mod view;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{AppContext, ClipboardItem, Entity, Focusable, Subscription, Task, Window};
use wings_composer::attach_menu::{file_reference, folder_reference};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings as s;
use wings_protocol::http_proxy::MAX_DOWNLOAD_BODY_BYTES;
use wings_shell::model::ToastTone;

pub(super) use self::menu::reveal_label;
pub(super) use self::preview::Shown as Draft;

use self::api::{ChangeKind, Entry, IgnoreCache};
use super::freshness::{self, Stale, parent, plain};
use super::{Cx, Tool, Ws, is_local, run_job, run_project_job, state, warn};
use crate::live_bridge::run_off_thread;

/// Most folders read again in one pass.
const MAX_REREAD_DIRS: usize = 32;
const SEARCH_DELAY: Duration = Duration::from_millis(200);

type Listing = Result<Vec<Entry>, String>;

/// Inline editor over one row.
pub(super) struct Renaming {
    pub(super) entry: Entry,
    pub(super) input: Entity<ComposerInput>,
    _events: Subscription,
}

/// The search field and its latest results.
pub(super) struct Search {
    pub(super) input: Entity<ComposerInput>,
    pub(super) query: String,
    pub(super) hits: Option<Vec<Entry>>,
    cancel: Arc<AtomicBool>,
    _task: Option<Task<()>>,
    _events: Subscription,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Everything the Files tool keeps for the current workspace.
#[derive(Default)]
pub(crate) struct FilesState {
    root: String,
    /// The project, naming its machine and profile as well.
    project: String,
    /// Editors opened so far.
    edits: u64,
    listings: HashMap<String, Listing>,
    loading: HashSet<String>,
    read_generation: u64,
    open: HashSet<String>,
    changes: HashMap<String, ChangeKind>,
    selected: Option<String>,
    show_ignored: bool,
    can_rename: bool,
    /// Repositories and ignore rules already looked up.
    ignore: IgnoreCache,
    /// When each folder was last asked for.
    read_at: HashMap<String, Instant>,
    loading_changes: bool,
    /// What changed in the tree while a preview covered it.
    tree_stale: Stale,
    /// Bumped to discard answers to questions asked before a refresh or toggle.
    epoch: u64,
    renaming: Option<Renaming>,
    search: Option<Search>,
    menu: Option<menu::Menu>,
    export: Option<export::Export>,
    preview: Option<preview::Shown>,
    scroll: gpui::UniformListScrollHandle,
}

impl FilesState {
    /// Whether a file context or export menu is currently open.
    pub(super) fn has_menu(&self) -> bool {
        self.menu.is_some() || self.export.is_some()
    }

    /// Closes any open file context or export menu.
    pub(super) fn dismiss_menus(&mut self) -> bool {
        self.menu.take().is_some() | self.export.take().is_some()
    }

    #[cfg(test)]
    pub(super) fn open_export_for_test(&mut self, position: gpui::Point<gpui::Pixels>) {
        self.export = Some(export::Export::open_for_test(position));
    }

    #[cfg(test)]
    pub(super) fn preview_summary_for_test(&self) -> String {
        match self.preview.as_ref().map(|p| (&p.entry.path, &p.content)) {
            None => "none".to_owned(),
            Some((p, preview::Content::Loading)) => format!("loading:{p}"),
            Some((p, preview::Content::Text { .. })) => format!("text:{p}"),
            Some((p, preview::Content::Image(_))) => format!("image:{p}"),
            Some((p, preview::Content::Held { title, .. })) => format!("held:{title}:{p}"),
            Some((p, preview::Content::Failed(_))) => format!("failed:{p}"),
        }
    }

    #[cfg(test)]
    pub(super) fn open_row_menu_for_test(
        ws: &mut Ws,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Cx<'_>,
    ) {
        menu::open(
            ws,
            api::Entry {
                name: "a.rs".into(),
                path: "a.rs".into(),
                is_dir: false,
            },
            position,
            cx,
        );
    }
}

/// Prepares the tree for the shown chat; called for every frame the tool is in front.
pub(super) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let scope = ws.browser_pane.tools.scope().cloned();
    let root = scope.as_ref().and_then(|c| c.cwd.clone());
    let root = root.unwrap_or_default();
    let project = scope.as_ref().map(|c| c.project_key(&root));
    let project = project.unwrap_or_default();
    // The same folder on another machine is another project.
    if state(ws).files.project != project {
        let panel = state(ws);
        let preview = panel.drafts.remove(&project);
        let next = FilesState {
            root: root.clone(),
            edits: panel.files.edits,
            project,
            preview,
            ..FilesState::default()
        };
        let left = std::mem::replace(&mut panel.files, next);
        // Edits wait for their chat to come back.
        if let Some(shown) = left.preview.filter(preview::Shown::holds_edits) {
            panel.drafts.insert(left.project, shown);
        }
        let now = cx.background_executor().now();
        state(ws).fresh.restart(Tool::Files, now);
        if let Some(scope) = scope.filter(|_| !root.is_empty()) {
            let show = state(ws).saved.shows_ignored(&scope.project_key(&root));
            state(ws).files.show_ignored = show;
            run_project_job(ws, cx, api::can_rename, |ws, can, _| {
                state(ws).files.can_rename = can;
            });
        }
    }
    let theme = crate::secondary_fallback::resolve_theme_with_skin(ws.theme, &ws.skin);
    markdown::sync(ws, Some(theme), cx);
    let files = &mut state(ws).files;
    if files.root.is_empty() {
        return;
    }
    if let Some(edit) = files.preview.as_ref().and_then(|p| p.edit.as_ref()) {
        edit.editor.update(cx, |editor, _| editor.set_theme(theme));
    }
    if files.preview.is_none() {
        let waiting = std::mem::take(&mut files.tree_stale);
        state(ws).fresh.mark_files(&waiting);
    }
    // The project is unchanged, but a previous gateway's reply cannot land.
    let files = &ws.browser_pane.tools.files;
    if is_reading(ws) && files.read_generation != ws.live.connection_generation {
        let files = &mut state(ws).files;
        files.loading.clear();
        files.loading_changes = false;
        freshness::changed(
            ws,
            &Stale {
                everything: true,
                ..Stale::default()
            },
            cx,
        );
    } else if !files.listings.contains_key(&root) && !files.loading.contains(&root) {
        freshness::note_read(ws, Tool::Files, cx);
        read_dirs(ws, vec![root], true, cx);
    }
    freshness::sync(ws, Tool::Files, window, cx);
}

pub(super) fn is_reading(ws: &Ws) -> bool {
    let files = &ws.browser_pane.tools.files;
    files.loading_changes || !files.loading.is_empty()
}

/// Whether a key belongs to the file on screen before any shortcut: everything while it is edited,
/// and adding picked lines to the message.
pub(crate) fn claims_key(
    ws: &Ws,
    event: &gpui::KeyDownEvent,
    window: &Window,
    cx: &gpui::App,
) -> bool {
    let panel = &ws.browser_pane.tools;
    let Some(shown) = panel.files.preview.as_ref() else {
        return false;
    };
    if let Some(edit) = &shown.edit {
        return edit.editor.focus_handle(cx).is_focused(window);
    }
    let here = panel.focus.as_ref().is_some_and(|f| f.is_focused(window));
    here && shown.shows_source()
        && shown.pick.is_some()
        && event.keystroke.key == "l"
        && keys::is_main(event)
}

#[cfg(test)]
pub(super) fn close_preview(ws: &mut Ws, cx: &mut Cx<'_>) {
    preview::close(ws, cx);
}

/// Whether the folder was asked for after `at`, so a change from then is already on screen.
pub(super) fn was_read_after(ws: &Ws, dir: &str, at: Instant) -> bool {
    let read = ws.browser_pane.tools.files.read_at.get(&plain(dir));
    read.is_some_and(|read| *read >= at)
}

/// The folders on screen, the workspace first.
pub(super) fn shown_dirs(ws: &Ws) -> Vec<String> {
    let files = &ws.browser_pane.tools.files;
    let mut dirs = vec![files.root.clone()];
    let open = files.rows().into_iter().filter(|r| r.open);
    dirs.extend(open.map(|r| r.entry.path).take(MAX_REREAD_DIRS));
    if let Some(shown) = &files.preview {
        let dir = parent(&shown.entry.path);
        if !dirs.iter().any(|d| plain(d) == plain(dir)) {
            dirs.push(dir.to_owned());
        }
    }
    dirs
}

/// Reads the marked parts that are on screen again. Returns `false` when it has to wait.
pub(super) fn read_stale(ws: &mut Ws, stale: &Stale, cx: &mut Cx<'_>) -> bool {
    let files = &mut state(ws).files;
    if files.renaming.is_some() {
        return false;
    }
    if let Some(shown) = &files.preview {
        // The preview covers the tree, which is read when it can be seen again.
        let check = stale.covers(parent(&shown.entry.path));
        files.tree_stale.add(stale);
        if check {
            preview::check(ws, cx);
        }
        return true;
    }
    let root = files.root.clone();
    let near = |d: &String| api::relative_to(&plain(&root), d).is_some();
    let all = stale.everything || stale.routine;
    if !all && !stale.git && !stale.dirs.iter().any(near) {
        return true;
    }
    let mut dirs = shown_dirs(ws);
    let files = &mut state(ws).files;
    // Closed folders are read when they are opened again.
    files
        .listings
        .retain(|d, _| dirs.contains(d) || !stale.covers(d));
    dirs.retain(|d| stale.covers(d));
    if all {
        // An unknown change may have touched the ignore rules as well.
        files.ignore.forget_rules(&root);
    } else {
        dirs.iter().for_each(|d| files.ignore.forget_rule(d));
    }
    if dirs.is_empty() {
        load_changes(ws, cx);
    } else {
        read_dirs(ws, dirs, true, cx);
    }
    true
}

fn store(files: &mut FilesState, dir: String, listing: Listing) {
    files.loading.remove(&dir);
    files.listings.insert(dir, listing);
}

/// Reads `dirs`, then how files differ from the last commit when `changes` is set. What is on
/// screen stays until the answers arrive.
fn read_dirs(ws: &mut Ws, dirs: Vec<String>, changes: bool, cx: &mut Cx<'_>) {
    let now = cx.background_executor().now();
    let generation = ws.live.connection_generation;
    let files = &mut state(ws).files;
    files.read_generation = generation;
    let (root, show, epoch) = (files.root.clone(), files.show_ignored, files.epoch);
    files.loading.extend(dirs.iter().cloned());
    files.read_at.extend(dirs.iter().map(|d| (plain(d), now)));
    let (asked, mut cache) = (dirs.clone(), files.ignore.clone());
    let sent = run_project_job(
        ws,
        cx,
        move |t| {
            let mut out = Vec::new();
            for dir in dirs {
                let listing = api::list_dir(t, &root, &dir, show, &mut cache);
                out.push((dir, listing));
            }
            (out, cache)
        },
        move |ws, (listings, cache), cx| {
            let files = &mut state(ws).files;
            if files.epoch != epoch {
                return;
            }
            files.ignore.absorb(cache);
            for (dir, listing) in listings {
                store(files, dir, listing);
            }
            if changes {
                load_changes(ws, cx);
            }
        },
    );
    if !sent {
        let files = &mut state(ws).files;
        for dir in asked {
            files.loading.remove(&dir);
            let offline = Err(super::view::OFFLINE.to_owned());
            files.listings.entry(dir).or_insert(offline);
        }
    }
}

fn load_changes(ws: &mut Ws, cx: &mut Cx<'_>) {
    let generation = ws.live.connection_generation;
    let files = &mut state(ws).files;
    files.read_generation = generation;
    let (root, epoch, mut cache) = (files.root.clone(), files.epoch, files.ignore.clone());
    let sent = run_project_job(
        ws,
        cx,
        move |t| (api::changes(t, &root, &mut cache), cache),
        move |ws, (changes, cache), _| {
            let files = &mut state(ws).files;
            if files.epoch == epoch {
                files.loading_changes = false;
                files.changes = changes;
                files.ignore.absorb(cache);
            }
        },
    );
    state(ws).files.loading_changes = sent;
}

/// Starts over from the root, forgetting folders that are closed.
pub(super) fn refresh(ws: &mut Ws, cx: &mut Cx<'_>) {
    let files = &mut state(ws).files;
    files.epoch += 1;
    files.loading.clear();
    files.loading_changes = false;
    let open = files.open.clone();
    let root = files.root.clone();
    files.listings.retain(|k, _| *k == root || open.contains(k));
    files.ignore = IgnoreCache::default();
    freshness::note_read(ws, Tool::Files, cx);
    let dirs = shown_dirs(ws);
    read_dirs(ws, dirs, true, cx);
    preview::check(ws, cx);
    cx.notify();
}

pub(super) fn collapse_all(ws: &mut Ws, cx: &mut Cx<'_>) {
    state(ws).files.open.clear();
    cx.notify();
}

pub(super) fn toggle_ignored(ws: &mut Ws, cx: &mut Cx<'_>) {
    let panel = state(ws);
    panel.files.show_ignored = !panel.files.show_ignored;
    let show = panel.files.show_ignored;
    if let Some(key) = panel
        .scope
        .as_ref()
        .map(|c| c.project_key(&panel.files.root))
    {
        panel.saved.set_shows_ignored(&key, show);
    }
    super::schedule_save(ws, cx);
    refresh(ws, cx);
    run_search(ws, cx);
}

pub(super) fn set_open(ws: &mut Ws, path: &str, open: bool, cx: &mut Cx<'_>) {
    let now = cx.background_executor().now();
    let files = &mut state(ws).files;
    if open {
        files.open.insert(path.to_owned());
        // While closed a folder is not followed, so an old listing is checked once.
        let old = |at: &Instant| now.saturating_duration_since(*at) >= freshness::SLOW_CHECK;
        let known = matches!(files.listings.get(path), Some(Ok(_)))
            && !files.read_at.get(&plain(path)).is_some_and(old);
        if !known && !files.loading.contains(path) {
            read_dirs(ws, vec![path.to_owned()], false, cx);
        }
    } else {
        files.open.remove(path);
    }
    cx.notify();
}

/// Opens a folder or previews a file.
pub(super) fn activate(ws: &mut Ws, entry: &Entry, cx: &mut Cx<'_>) {
    let files = &mut state(ws).files;
    files.selected = Some(entry.path.clone());
    if entry.is_dir {
        let open = files.open.contains(&entry.path);
        set_open(ws, &entry.path, !open, cx);
    } else {
        preview::show(ws, entry.clone(), cx);
    }
}

/// Previews `entry`, reading the workspace first when the tool has just opened.
pub(super) fn open_preview(ws: &mut Ws, entry: Entry, cx: &mut Cx<'_>) {
    let shown = ws.browser_pane.tools.files.preview.as_ref();
    if shown.is_some_and(|p| p.holds_edits() && p.entry.path == entry.path) {
        return;
    }
    if edit::is_dirty(ws) {
        return edit::leave(ws, edit::Leave::File(entry), cx);
    }
    state(ws).files.selected = Some(entry.path.clone());
    preview::show(ws, entry, cx);
}

impl FilesState {
    /// An attached file belongs to the chat it is attached in.
    pub(super) fn forget_draft(&mut self) {
        self.preview.take_if(|shown| shown.draft);
    }
}

pub(super) fn show_draft(ws: &mut Ws, name: String, data: &[u8], cx: &mut Cx<'_>) {
    preview::show_draft(ws, name, data, cx);
}

pub(super) fn show_held(
    ws: &mut Ws,
    entry: Entry,
    title: &'static str,
    body: Option<String>,
    cx: &mut Cx<'_>,
) {
    preview::show_held(ws, entry, title, body, cx);
}

pub(super) fn show_image_bytes(
    ws: &mut Ws,
    entry: Entry,
    mime: &str,
    bytes: Vec<u8>,
    cx: &mut Cx<'_>,
) {
    preview::show_image_bytes(ws, entry, mime, bytes, cx);
}

/// Opens the folders above `path` and selects it.
pub(super) fn show_in_tree(ws: &mut Ws, path: &str, cx: &mut Cx<'_>) {
    if edit::is_dirty(ws) {
        return edit::leave(ws, edit::Leave::Tree(path.to_owned()), cx);
    }
    let root = state(ws).files.root.clone();
    let Some(rel) = api::relative_to(&root, path).filter(|r| !r.is_empty()) else {
        return warn(ws, s::FILE_MENU_REVEAL_MISSING, None, cx);
    };
    let files = &mut state(ws).files;
    (files.preview, files.search) = (None, None);
    files.selected = Some(path.to_owned());
    let mut dir = root;
    let parts: Vec<&str> = rel.split('/').collect();
    for part in &parts[..parts.len() - 1] {
        dir = api::join(&dir, part);
        set_open(ws, &dir, true, cx);
    }
    cx.notify();
}

/// Formats `entry` as an inline `@file:` or `@folder:` reference relative to the workspace root.
pub(super) fn entry_reference(root: &str, entry: &Entry) -> Option<String> {
    let path = api::relative_to(root, &entry.path).filter(|p| !p.is_empty());
    let path = path.unwrap_or_else(|| entry.path.clone());
    if entry.is_dir {
        folder_reference(&path)
    } else {
        file_reference(&path)
    }
}

/// Adds the entry to the message being written.
pub(super) fn attach(ws: &mut Ws, entry: &Entry, window: &mut Window, cx: &mut Cx<'_>) {
    match entry_reference(&ws.browser_pane.tools.files.root, entry) {
        Some(text) => ws.insert_reference(&text, window, cx),
        None => warn(ws, s::DESKTOP_ATTACH_FAILED, None, cx),
    }
}

pub(super) fn copy_path(ws: &mut Ws, entry: &Entry, relative: bool, cx: &mut Cx<'_>) {
    let root = &ws.browser_pane.tools.files.root;
    let path = if relative {
        api::relative_to(root, &entry.path)
    } else {
        Some(entry.path.clone())
    };
    if let Some(path) = path {
        copy_text(ws, path, cx);
    }
}

pub(super) fn copy_text(ws: &mut Ws, path: String, cx: &mut Cx<'_>) {
    cx.write_to_clipboard(ClipboardItem::new_string(path));
    ws.push_toast(s::FILE_MENU_PATH_COPIED, None, ToastTone::Success);
    cx.notify();
}

/// Shows the entry in the system file manager, when it is on this computer.
pub(super) fn reveal(ws: &mut Ws, entry: &Entry, cx: &mut Cx<'_>) {
    if !is_local(ws) {
        return warn(ws, s::FILE_MENU_REVEAL_UNAVAILABLE, None, cx);
    }
    let path = PathBuf::from(&entry.path);
    if path.is_absolute() && path.symlink_metadata().is_ok() {
        cx.reveal_path(&path);
    } else {
        warn(ws, s::FILE_MENU_REVEAL_MISSING, None, cx);
    }
}

/// Marks the folder holding `path` as changed.
fn folder_of(path: &str) -> Stale {
    Stale {
        dirs: HashSet::from([plain(parent(path))]),
        ..Stale::default()
    }
}

/// Moves a confirmed entry to this computer's Trash.
pub(super) fn trash(ws: &mut Ws, entry: Entry, cx: &mut Cx<'_>) {
    trash_with(ws, entry, wings_platform::trash::move_to_trash, cx);
}

fn trash_with<E: std::fmt::Display>(
    ws: &mut Ws,
    entry: Entry,
    remove: impl FnOnce(&std::path::Path) -> Result<(), E> + Send + 'static,
    cx: &mut Cx<'_>,
) {
    let root = ws.browser_pane.tools.files.root.clone();
    let inside = api::relative_to(&root, &entry.path).is_some_and(|rel| !rel.is_empty());
    if !inside || !is_local(ws) {
        return warn(ws, s::FILE_MENU_REVEAL_UNAVAILABLE, None, cx);
    }
    let path = entry.path.clone();
    let sent = run_job(
        ws,
        cx,
        move |t| {
            if !api::is_same_local_entry(t, &entry) {
                return Err(s::FILE_MENU_REVEAL_UNAVAILABLE.to_owned());
            }
            remove(std::path::Path::new(&entry.path)).map_err(|e| e.to_string())
        },
        move |ws, result, cx| {
            if let Err(e) = result {
                warn(ws, s::ERRORS_GENERIC_FAILURE, Some(&e), cx);
            }
            freshness::changed(ws, &folder_of(&path), cx);
        },
    );
    if !sent {
        warn(ws, super::view::OFFLINE, None, cx);
    }
}

/// Saves a file from another machine to a location the user picks.
pub(super) fn download(ws: &mut Ws, entry: &Entry, cx: &mut Cx<'_>) {
    let path = entry.path.clone();
    let name = entry.name.clone();
    let sent = run_job(
        ws,
        cx,
        move |t| api::download(t, &path, MAX_DOWNLOAD_BODY_BYTES),
        move |ws, result, cx| match result {
            Ok(bytes) => save_download(&name, bytes, cx),
            Err(e) => warn(ws, s::FILE_MENU_DOWNLOAD_FAILED, Some(&e), cx),
        },
    );
    if !sent {
        warn(ws, s::FILE_MENU_DOWNLOAD_FAILED, None, cx);
    }
}

fn save_download(name: &str, bytes: Vec<u8>, cx: &mut Cx<'_>) {
    let (dir, _) = crate::live_bridge::parse_save_prompt_target(&serde_json::Value::Null);
    let picked = cx.prompt_for_new_path(&dir, Some(name));
    cx.spawn(async move |weak, cx| {
        let Ok(Ok(Some(dest))) = picked.await else {
            return;
        };
        let saved = run_off_thread("wings-save-download", move || {
            std::fs::write(&dest, &bytes).map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|| Err(String::new()));
        let _ = weak.update(cx, |ws, cx| match saved {
            Ok(()) => {
                ws.push_toast(s::FILE_MENU_DOWNLOAD_SAVED, None, ToastTone::Success);
                cx.notify();
            }
            Err(e) => warn(ws, s::FILE_MENU_DOWNLOAD_FAILED, Some(&e), cx),
        });
    })
    .detach();
}

/// Starts editing the entry's name in its row.
pub(super) fn begin_rename(ws: &mut Ws, entry: Entry, window: &mut Window, cx: &mut Cx<'_>) {
    if !state(ws).files.can_rename {
        return;
    }
    let name = entry.name.clone();
    let input = cx.new(|cx| {
        let mut input = ComposerInput::new(s::FILE_MENU_RENAME_LABEL, true, cx);
        input.set_text(name, cx);
        input.select_all();
        input
    });
    let events = cx.subscribe_in(&input, window, |ws, _, event, window, cx| match event {
        ComposerInputEvent::Submit(text) => finish_rename(ws, Some(text.clone()), window, cx),
        ComposerInputEvent::Escape => finish_rename(ws, None, window, cx),
        ComposerInputEvent::FocusChanged(false) => {
            let text = state(ws).files.renaming.as_ref();
            let text = text.map(|r| r.input.read(cx).text().to_owned());
            finish_rename(ws, text, window, cx);
        }
        _ => {}
    });
    window.focus(&input.focus_handle(cx), cx);
    state(ws).files.renaming = Some(Renaming {
        entry,
        input,
        _events: events,
    });
    cx.notify();
}

fn finish_rename(ws: &mut Ws, name: Option<String>, window: &mut Window, cx: &mut Cx<'_>) {
    let Some(renaming) = state(ws).files.renaming.take() else {
        return;
    };
    if renaming.input.focus_handle(cx).is_focused(window) {
        let focus = super::focus_handle(ws, cx);
        window.focus(&focus, cx);
    }
    cx.notify();
    let entry = renaming.entry;
    let Some(name) = name.map(|n| n.trim().to_owned()) else {
        return;
    };
    if name.is_empty() || name == entry.name {
        return;
    }
    let was = entry.path.clone();
    let sent = run_job(
        ws,
        cx,
        move |t| api::rename(t, &entry.path, &name),
        move |ws, result, cx| {
            match result {
                Ok(path) => {
                    let files = &mut state(ws).files;
                    if files.open.remove(&was) {
                        files.open.insert(path.clone());
                        read_dirs(ws, vec![path.clone()], false, cx);
                    }
                    state(ws).files.selected = Some(path);
                }
                Err(e) => warn(ws, s::ERRORS_GENERIC_FAILURE, Some(&e), cx),
            }
            freshness::changed(ws, &folder_of(&was), cx);
        },
    );
    if !sent {
        warn(ws, super::view::OFFLINE, None, cx);
    }
}

/// Shows or hides the search field.
pub(super) fn toggle_search(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    cx.notify();
    if state(ws).files.search.take().is_some() {
        let focus = super::focus_handle(ws, cx);
        return window.focus(&focus, cx);
    }
    let input = cx.new(|cx| ComposerInput::new(s::REDESIGN_LIBRARY_SEARCH_FILE, true, cx));
    let events = cx.subscribe_in(&input, window, |ws, _, event, window, cx| match event {
        ComposerInputEvent::Changed(text) => {
            if let Some(search) = state(ws).files.search.as_mut() {
                search.query = text.trim().to_owned();
            }
            run_search(ws, cx);
        }
        ComposerInputEvent::Escape => toggle_search(ws, window, cx),
        _ => {}
    });
    window.focus(&input.focus_handle(cx), cx);
    state(ws).files.search = Some(Search {
        input,
        query: String::new(),
        hits: None,
        cancel: Arc::default(),
        _task: None,
        _events: events,
    });
}

/// Searches again after a short pause, abandoning the search it replaces.
fn run_search(ws: &mut Ws, cx: &mut Cx<'_>) {
    let files = &mut state(ws).files;
    let (root, show) = (files.root.clone(), files.show_ignored);
    let Some(search) = files.search.as_mut() else {
        return;
    };
    search.cancel.store(true, Ordering::Relaxed);
    (search.cancel, search.hits) = (Arc::default(), None);
    cx.notify();
    if search.query.is_empty() {
        search._task = None;
        return;
    }
    let (query, cancel) = (search.query.clone(), Arc::clone(&search.cancel));
    search._task = Some(cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(SEARCH_DELAY).await;
        let _ = weak.update(cx, |ws, cx| {
            let mine = Arc::clone(&cancel);
            let sent = run_job(
                ws,
                cx,
                move |t| api::search(t, &root, &query, show, &cancel),
                move |ws, hits, _| {
                    if let Some(search) = state(ws).files.search.as_mut()
                        && Arc::ptr_eq(&search.cancel, &mine)
                    {
                        search.hits = Some(hits);
                    }
                },
            );
            if !sent && let Some(search) = state(ws).files.search.as_mut() {
                search.hits = Some(Vec::new());
            }
        });
    }));
}

#[cfg(test)]
mod tests;
