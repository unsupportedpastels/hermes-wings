//! Review tool: the changes in the chat's repository, their diffs, and staging, discarding,
//! committing, and opening a pull request.

pub(crate) mod api;
mod menu;
pub(crate) mod ship;
mod tree;
mod turn;
mod turn_paths;
pub(crate) use turn::open_at;
pub(super) mod view;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, UniformListScrollHandle, Window};
use wings_i18n::generated::strings as s;
use wings_transcript::{TranscriptSelection, selection_panel};

use self::api::{Change, DiffLine, DiffScope, Mutation};
use super::confirm::{self, Action};
use super::files::api::{Entry, join};
use super::freshness::{self, Stale, parent, plain};
use super::panel_sel::LazyLineColors;
use super::{Cx, Tool, Ws, files, state, warn};
use crate::globals::ProtocolClientGlobal;
use crate::live_rest_ext::RestTarget;
use crate::workspace_mutations::norm_profile;

/// How old the pull request information may get before the end of a turn looks it up again.
const SHIP_AGE: Duration = Duration::from_secs(30);
/// Most folders with changes that are watched.
const MAX_SHOWN_DIRS: usize = 32;
/// Most folders whose turn start is remembered.
const MAX_TURN_BASES: usize = 8;

fn widest_line(lines: &[DiffLine]) -> Option<usize> {
    #[cfg(test)]
    view::DIFF_WIDEST_SCANS.with(|c| c.set(c.get() + lines.len()));
    lines
        .iter()
        .enumerate()
        .max_by_key(|(_, l)| l.text.len())
        .map(|(i, _)| i)
}

/// The selected file and its diff; `None` while the diff is loading.
pub(super) struct Selected {
    pub(super) change: Change,
    pub(super) lines: Option<Arc<Vec<DiffLine>>>,
    /// Index of the longest diff line, computed once per loaded diff.
    pub(super) widest: Option<usize>,
    /// Lazy per-visible-line syntax token cache for `change.path`.
    pub(super) colors: Rc<LazyLineColors>,
    /// Reused transcript selection for the open diff.
    pub(super) selection: TranscriptSelection,
    /// Scroll handle shared by `uniform_list` and drag-edge auto-scroll.
    pub(super) scroll: UniformListScrollHandle,
}

impl Selected {
    pub(super) fn new(change: Change, lines: Option<Arc<Vec<DiffLine>>>) -> Self {
        let widest = lines.as_deref().and_then(|l| widest_line(l));
        let colors = Rc::new(LazyLineColors::for_path(&change.path));
        Self {
            change,
            lines,
            widest,
            colors,
            selection: TranscriptSelection::default(),
            scroll: UniformListScrollHandle::new(),
        }
    }

    fn set_lines(&mut self, next: Vec<DiffLine>) {
        if self.lines.as_deref().map(Vec::as_slice) == Some(next.as_slice()) {
            return;
        }
        let _ = self.selection.clear();
        self.colors.clear();
        self.widest = widest_line(&next);
        self.lines = Some(Arc::new(next));
    }
}

/// Everything the Review tool keeps for the current project.
#[derive(Default)]
pub(crate) struct ReviewState {
    project: Option<String>,
    generation: u64,
    drafts: HashMap<String, String>,
    cwd: Option<String>,
    /// `None` until looked up; `Some(None)` outside a repository.
    repo: Option<Option<String>>,
    files: Vec<Change>,
    loading: bool,
    /// The last read failed, with the reason.
    failed: Option<String>,
    closed: HashSet<String>,
    selected: Option<Selected>,
    /// Discards list answers that a newer request replaced.
    list_seq: u64,
    diff_seq: u64,
    /// When the list and the pull request information were last asked for.
    read_at: Option<Instant>,
    ship_at: Option<Instant>,
    /// The open diff is read again even when its file is listed as before.
    reload_diff: bool,
    menu: Option<menu::Menu>,
    ship: ship::ShipState,
    scroll: gpui::UniformListScrollHandle,
    pub(super) serial: u64,
    turn: Option<turn::Turn>,
    auto_scope: Option<DiffScope>,
}

impl ReviewState {
    /// Keep only unsent text across tool lifetimes, never the previous
    /// repository's files, in-flight flags or commit target.
    pub(super) fn leave(&mut self, cx: &App) {
        let mut drafts = std::mem::take(&mut self.drafts);
        if let Some(project) = self.project.take()
            && let Some(text) = self.ship.text(cx).filter(|s| !s.is_empty())
        {
            drafts.insert(project, text.to_owned());
        }
        *self = Self {
            serial: self.serial.wrapping_add(1),
            drafts,
            ..Self::default()
        };
    }

    pub(crate) fn has_menu(&self) -> bool {
        self.menu.is_some()
            || self
                .selected
                .as_ref()
                .is_some_and(|s| s.selection.has_context_menu())
    }

    pub(crate) fn dismiss_menus(&mut self) -> bool {
        let ctx = self
            .selected
            .as_ref()
            .is_some_and(|s| s.selection.dismiss_context_menu());
        self.menu.take().is_some() || ctx
    }

    pub(super) fn is_ship_focused(&self, window: &Window, cx: &App) -> bool {
        self.ship.is_focused(window, cx)
    }

    pub(super) fn dismiss_selection(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|s| selection_panel::dismiss(&s.selection))
    }

    pub(super) fn selected_text(&self) -> String {
        let Some(shown) = self.selected.as_ref() else {
            return String::new();
        };
        let Some(lines) = shown.lines.as_deref() else {
            return String::new();
        };
        selection_panel::selected_text(&shown.selection, lines.len(), |i| &lines[i].text)
    }

    pub(super) fn select_all_text(&mut self) -> (bool, bool) {
        let Some(shown) = self.selected.as_ref() else {
            return (false, false);
        };
        let Some(lines) = shown.lines.as_deref().filter(|l| !l.is_empty()) else {
            return (false, false);
        };
        let total_bytes = lines.iter().map(|l| l.text.len() + 1).sum();
        let mut joined = String::with_capacity(total_bytes);
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                joined.push('\n');
            }
            joined.push_str(&line.text);
        }
        let changed = selection_panel::select_all(&shown.selection, joined);
        (changed, shown.selection.has_selection())
    }

    #[cfg(test)]
    pub(super) fn open_row_menu_for_test(
        ws: &mut Ws,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Cx<'_>,
    ) {
        menu::open(
            ws,
            api::Change {
                path: "a.rs".into(),
                added: 1,
                removed: 0,
                status: 'M',
                staged: false,
            },
            position,
            cx,
        );
    }
}

/// The last baseline for each shown chat and its root. A later capture wins
/// even if the previous turn's HEAD request is still in flight.
#[derive(Default)]
pub(crate) struct TurnBases {
    running: HashSet<u64>,
    bases: Vec<Base>,
    seq: u64,
}
struct Base {
    owner: super::Scope,
    seq: u64,
    root: Option<String>,
    sha: Option<String>,
}
impl TurnBases {
    fn for_scope(&self, owner: &super::Scope) -> Vec<(String, String)> {
        self.bases
            .iter()
            .filter(|base| base.owner.same_chat(owner))
            .flat_map(|base| {
                base.owner
                    .cwd
                    .iter()
                    .chain(base.root.iter())
                    .filter_map(|dir| Some((dir.clone(), base.sha.clone()?)))
            })
            .collect()
    }
}

/// Record the displayed chat's start even when the user first opens Review
/// after the agent has already committed. Never probe a background slot via
/// the active connection.
pub(super) fn watch_turns(ws: &mut Ws, cx: &mut Cx<'_>) {
    if !ws.is_live_mode() {
        return;
    }
    let Some(client) = cx.try_global::<ProtocolClientGlobal>() else {
        return;
    };
    let running: HashSet<_> = client
        .0
        .tabs
        .iter()
        .filter(|tab| tab.chat.busy)
        .map(|tab| tab.view_id)
        .collect();
    if ws.browser_pane.tools.turns.running == running {
        return;
    }
    let owner = super::Scope::capture(ws, cx);
    let started = client.0.tabs.iter().any(|tab| {
        running.contains(&tab.view_id)
            && !ws.browser_pane.tools.turns.running.contains(&tab.view_id)
            && owner.is_chat(&tab.chat.stored)
            && norm_profile(&tab.profile) == owner.profile
    });
    state(ws).turns.running = running;
    if started && let Some(cwd) = owner.cwd.as_ref() {
        // A deliberately hidden panel is quiescent. Invalidate the preceding
        // baseline; a card can still use Branch or its tool capture.
        if state(ws).resume.is_some() {
            state(ws)
                .turns
                .bases
                .retain(|base| !base.owner.same_chat(&owner));
        } else {
            record_turn_base(ws, cwd.clone(), cx);
        }
    }
}

fn record_turn_base(ws: &mut Ws, cwd: String, cx: &Cx<'_>) {
    let owner = super::Scope::capture(ws, cx);
    let target = owner.target(ws, cx);
    let asked = owner.clone();
    let turns = &mut state(ws).turns;
    turns.bases.retain(|base| !base.owner.same_chat(&owner));
    turns.seq += 1;
    let seq = turns.seq;
    turns.bases.push(Base {
        owner,
        seq,
        root: None,
        sha: None,
    });
    if turns.bases.len() > MAX_TURN_BASES {
        turns.bases.remove(0);
    }
    let Some(target) = target else {
        return;
    };
    let Ok(reply) = target.clone().spawn_blocking("wings-turn-base", move |t| {
        let sha = api::head(t, &cwd)?;
        Some((sha, api::repo(t, &cwd)))
    }) else {
        return;
    };
    cx.spawn(async move |weak, cx| {
        let Ok(Some((sha, root))) = reply.recv().await else {
            return;
        };
        let _ = weak.update(cx, |ws, cx| {
            if asked.reaches(&target, ws, cx)
                && let Some(base) = state(ws).turns.bases.iter_mut().find(|b| b.seq == seq)
            {
                base.sha = Some(sha);
                base.root = root;
            }
        });
    })
    .detach();
}

/// Prepares the list for the shown chat; called for every frame the tool is in front.
pub(super) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let generation = ws.live.connection_generation;
    let panel = state(ws);
    let review = &mut panel.review;
    if review.turn.is_some() {
        if review.repo.as_ref().is_some_and(Option::is_some) {
            freshness::sync(ws, Tool::Review, window, cx);
        }
        return;
    }
    let project = panel
        .scope
        .as_ref()
        .and_then(|s| s.cwd.as_ref().map(|root| s.project_key(root)));
    if review.project != project {
        review.leave(cx);
        let draft = project.as_ref().and_then(|key| review.drafts.remove(key));
        review.project = project;
        review.cwd = panel.scope.as_ref().and_then(|s| s.cwd.clone());
        review.generation = generation;
        panel
            .fresh
            .restart(Tool::Review, cx.background_executor().now());
        ship::prepare(ws, draft, window, cx);
    } else if review.generation != generation {
        // The freshness tracker handles reconnect. Retire only pending work.
        review.generation = generation;
        review.loading = false;
        review.ship.retire_pending();
    }
    let review = &state(ws).review;
    if review.cwd.is_none() {
        return;
    }
    if review.read_at.is_none() {
        refresh(ws, cx);
        ship::refresh(ws, cx);
    }
    freshness::sync(ws, Tool::Review, window, cx);
}

pub(super) fn is_reading(ws: &Ws) -> bool {
    ws.browser_pane.tools.review.loading
}

pub(super) fn was_read_after(ws: &Ws, at: Instant) -> bool {
    let read = ws.browser_pane.tools.review.read_at;
    read.is_some_and(|read| read >= at)
}

/// The repository, and the folders holding the listed changes.
pub(super) fn shown_dirs(ws: &Ws) -> Vec<String> {
    let review = &ws.browser_pane.tools.review;
    let Some(repo) = review.repo.clone().flatten() else {
        return Vec::new();
    };
    let mut dirs = vec![repo.clone()];
    for file in &review.files {
        let dir = parent(&join(&repo, &file.path)).to_owned();
        // A deleted folder cannot be watched and has nothing more to report.
        if file.status != 'D' && !dirs.contains(&dir) {
            dirs.push(dir);
        }
        if dirs.len() == MAX_SHOWN_DIRS {
            break;
        }
    }
    dirs
}

/// Reads the list again after something changed. Returns `false` when it has to wait.
pub(super) fn read_stale(ws: &mut Ws, stale: &Stale, cx: &mut Cx<'_>) -> bool {
    let panel = state(ws);
    let cwd = panel.scope.as_ref().and_then(|s| s.cwd.clone());
    let review = &panel.review;
    let repo = review.repo.clone().flatten();
    let holds = |root: &str, d: &str| super::files::api::relative_to(&plain(root), d).is_some();
    let near = |d: &String| repo.as_deref().is_none_or(|r| holds(r, d));
    // Tools name files by the chat's folder, which can be a link or a short Windows name.
    let renamed = |d: &String| !near(d) && cwd.as_deref().is_some_and(|c| holds(c, d));
    let renamed = stale.dirs.iter().any(renamed);
    let all = stale.everything || stale.routine;
    if !all && !stale.git && !renamed && !stale.dirs.iter().any(near) {
        return true;
    }
    let open = review.selected.as_ref().map(|q| q.change.path.clone());
    let reload = open.zip(repo).is_some_and(|(file, repo)| {
        stale.git || renamed || stale.covers(parent(&join(&repo, &file)))
    });
    read_list(ws, reload, cx);
    let now = cx.background_executor().now();
    let old = |at: Instant| now.saturating_duration_since(at) >= SHIP_AGE;
    // A tool call says which folder it changed; the rest may have moved the branch. Looking the
    // pull request up makes the gateway ask its host, so a routine check leaves it alone.
    if (stale.everything || stale.git) && state(ws).review.ship_at.is_none_or(old) {
        ship::refresh(ws, cx);
    }
    true
}

fn base_for(ws: &Ws, scope: DiffScope) -> Option<String> {
    let panel = &ws.browser_pane.tools;
    let cwd = panel.review.cwd.as_deref()?;
    if scope != DiffScope::LastTurn {
        return None;
    }
    panel
        .turns
        .for_scope(panel.scope()?)
        .into_iter()
        .find(|(dir, _)| dir == cwd)
        .map(|(_, sha)| sha)
}

/// Reads the list and the open diff again.
pub(super) fn refresh(ws: &mut Ws, cx: &mut Cx<'_>) {
    read_list(ws, true, cx);
}

/// Reads the list again. The open diff follows its file, and is read again when `reload` is set
/// or its file is listed differently.
fn read_list(ws: &mut Ws, reload: bool, cx: &mut Cx<'_>) {
    if state(ws).review.turn.is_some() && state(ws).review.repo.as_ref().is_none_or(Option::is_none)
    {
        return;
    }
    freshness::note_read(ws, Tool::Review, cx);
    let now = cx.background_executor().now();
    let scope = state(ws).review_scope();
    let base = base_for(ws, scope);
    let review = &mut state(ws).review;
    let Some(cwd) = review.cwd.clone() else {
        return;
    };
    review.list_seq += 1;
    review.read_at = Some(now);
    review.reload_diff |= reload;
    (review.loading, review.menu) = (true, None);
    let seq = review.list_seq;
    let known = review.repo.clone().flatten();
    let sent = run_project_job(
        ws,
        cx,
        move |t| {
            let repo = known.or_else(|| api::repo(t, &cwd));
            let files = repo
                .as_deref()
                .map(|r| api::list(t, r, scope, base.as_deref()));
            (repo, files.unwrap_or_else(|| Ok(Vec::new())))
        },
        move |ws, (repo, listed), cx| {
            let review = &mut state(ws).review;
            if review.list_seq != seq {
                return;
            }
            review.loading = false;
            // A folder that has since become a repository is looked up again next time.
            review.repo = Some(repo);
            match listed {
                Ok(files) => (review.files, review.failed) = (files, None),
                Err(e) => (review.files, review.failed) = (Vec::new(), Some(e)),
            }
            follow_selection(ws, cx);
        },
    );
    if !sent {
        let review = &mut state(ws).review;
        review.loading = false;
        review.failed = Some(super::view::OFFLINE.to_owned());
    }
    cx.notify();
}

fn follow_selection(ws: &mut Ws, cx: &mut Cx<'_>) {
    let review = &mut state(ws).review;
    let reload = std::mem::take(&mut review.reload_diff);
    let Some(selected) = review.selected.as_ref() else {
        return;
    };
    let old = selected.change.clone();
    match review.files.iter().find(|f| f.path == old.path).cloned() {
        Some(change) if !reload && change == old => {}
        Some(change) => load_diff(ws, change, cx),
        None => review.selected = None,
    }
}

/// Shows the diff of `change`.
pub(super) fn select(ws: &mut Ws, change: Change, cx: &mut Cx<'_>) {
    state(ws).review.selected = None;
    load_diff(ws, change, cx);
    cx.notify();
}

pub(super) fn clear_selection(ws: &mut Ws, cx: &mut Cx<'_>) {
    state(ws).review.selected = None;
    cx.notify();
}

fn load_diff(ws: &mut Ws, change: Change, cx: &mut Cx<'_>) {
    let scope = state(ws).review_scope();
    let base = base_for(ws, scope);
    let review = &mut state(ws).review;
    let Some(repo) = review.repo.clone().flatten() else {
        return;
    };
    review.diff_seq += 1;
    let seq = review.diff_seq;
    let prev = review
        .selected
        .take()
        .filter(|q| q.change.path == change.path);
    review.selected = Some(match prev {
        Some(mut existing) => {
            existing.change = change.clone();
            existing
        }
        None => Selected::new(change.clone(), None),
    });
    run_project_job(
        ws,
        cx,
        move |t| api::diff(t, &repo, &change, scope, base.as_deref()),
        move |ws, lines, _| {
            let review = &mut state(ws).review;
            if review.diff_seq == seq
                && let Some(selected) = review.selected.as_mut()
            {
                selected.set_lines(lines.unwrap_or_default());
            }
        },
    );
}

pub(super) fn set_scope(ws: &mut Ws, scope: DiffScope, cx: &mut Cx<'_>) {
    let panel = state(ws);
    if panel.review_scope() == scope {
        return;
    }
    panel.review.auto_scope = None;
    panel.saved.review.scope = scope;
    (panel.review.files, panel.review.selected) = (Vec::new(), None);
    super::schedule_save(ws, cx);
    refresh(ws, cx);
}

pub(super) fn toggle_layout(ws: &mut Ws, cx: &mut Cx<'_>) {
    let prefs = &mut state(ws).saved.review;
    prefs.flat = !prefs.flat;
    super::schedule_save(ws, cx);
    cx.notify();
}

pub(super) fn toggle_folder(ws: &mut Ws, id: &str, cx: &mut Cx<'_>) {
    let closed = &mut state(ws).review.closed;
    if !closed.remove(id) {
        closed.insert(id.to_owned());
    }
    cx.notify();
}

/// Stages, unstages, or (after its confirmation) discards one file, or everything.
pub(super) fn mutate(ws: &mut Ws, mutation: Mutation, file: Option<String>, cx: &mut Cx<'_>) {
    let label = match mutation {
        Mutation::Stage => s::STATUS_STACK_CODING_STAGE,
        Mutation::Unstage => s::STATUS_STACK_CODING_UNSTAGE,
        Mutation::Revert => s::STATUS_STACK_CODING_REVERT,
    };
    let panel = state(ws);
    let editable = panel.editable()
        && file
            .as_ref()
            .is_none_or(|path| panel.review.files.iter().any(|f| f.path == *path));
    let Some(repo) = panel.review.repo.clone().flatten().filter(|_| editable) else {
        return;
    };
    let sent = run_project_job(
        ws,
        cx,
        move |t| api::mutate(t, &repo, mutation, file.as_deref()),
        move |ws, result, cx| {
            if let Err(e) = result {
                warn(ws, label, Some(&e), cx);
            }
            // Discarding rewrites files; staging only changes how they are marked.
            state(ws).fresh.mark_files(&Stale {
                everything: mutation == Mutation::Revert,
                git: true,
                ..Stale::default()
            });
            refresh(ws, cx);
        },
    );
    if !sent {
        warn(ws, super::view::OFFLINE, None, cx);
    }
}

pub(super) fn toggle_staged(ws: &mut Ws, change: &Change, cx: &mut Cx<'_>) {
    let mutation = if change.staged {
        Mutation::Unstage
    } else {
        Mutation::Stage
    };
    mutate(ws, mutation, Some(change.path.clone()), cx);
}

/// Asks before discarding `file`, or every change when `None`.
pub(super) fn ask_revert(ws: &mut Ws, file: Option<String>, window: &mut Window, cx: &mut Cx<'_>) {
    confirm::ask(ws, Action::Revert(file), window, cx);
}

/// The changed file as an entry the Files tool understands.
fn entry(ws: &Ws, change: &Change) -> Option<Entry> {
    let repo = ws.browser_pane.tools.review.repo.clone().flatten()?;
    let name = change.path.rsplit('/').next().unwrap_or(&change.path);
    Some(Entry {
        name: name.to_owned(),
        path: join(&repo, &change.path),
        is_dir: false,
    })
}

/// Opens the file itself in the Files tool.
pub(super) fn open_file(ws: &mut Ws, change: &Change, window: &mut Window, cx: &mut Cx<'_>) {
    if let Some(entry) = entry(ws, change) {
        super::open(ws, Tool::Files, window, cx);
        files::open_preview(ws, entry, cx);
    }
}

/// Toggles Review for its shortcut: brings it forward, or closes it when it is in front.
pub(crate) fn toggle(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if ws.browser_pane.tools.front() == Some(Tool::Review) {
        super::close(ws, Tool::Review, window, cx);
    } else {
        open_project(ws, window, cx);
    }
}

/// A listener can still belong to the previous frame before the next draw.
fn current(ws: &Ws, serial: u64, cx: &Cx<'_>) -> bool {
    let panel = &ws.browser_pane.tools;
    panel.front() == Some(Tool::Review)
        && panel.review.serial == serial
        && panel.scope() == Some(&super::Scope::capture(ws, cx))
}
fn guard(
    serial: u64,
    run: impl Fn(&mut Ws, &mut Window, &mut Cx<'_>) + 'static,
) -> impl Fn(&mut Ws, &mut Window, &mut Cx<'_>) + 'static {
    move |ws, w, cx| {
        if current(ws, serial, cx) {
            run(ws, w, cx);
        }
    }
}

/// Jobs started in a previous repository must not complete in a later one,
/// even when both openings are in the same chat and list sequence numbers repeat.
fn run_project_job<T: Send + 'static>(
    ws: &Ws,
    cx: &Cx<'_>,
    job: impl FnOnce(&RestTarget) -> T + Send + 'static,
    done: impl FnOnce(&mut Ws, T, &mut Cx<'_>) + 'static,
) -> bool {
    let serial = ws.browser_pane.tools.review.serial;
    super::run_project_job(ws, cx, job, move |ws, out, cx| {
        if state(ws).review.serial == serial {
            done(ws, out, cx);
        }
    })
}

pub(super) fn retire_turn(ws: &mut Ws, cx: &App) {
    let panel = state(ws);
    if let Some(turn) = &panel.review.turn
        && (Some(&turn.owner) != panel.scope.as_ref()
            || (turn.pending && panel.front() != Some(Tool::Review)))
    {
        panel.review.leave(cx);
    }
}

pub(crate) fn open_project(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if state(ws).review.turn.is_some() {
        state(ws).review.leave(cx);
    }
    super::open(ws, Tool::Review, window, cx);
}

impl super::RightPanelState {
    fn review_scope(&self) -> DiffScope {
        self.review.auto_scope.unwrap_or(self.saved.review.scope)
    }
    fn editable(&self) -> bool {
        self.review_scope() == DiffScope::Uncommitted
            && self.review.repo.as_ref().is_some_and(Option::is_some)
    }
}

#[cfg(test)]
mod diff_select_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod turn_tests;
