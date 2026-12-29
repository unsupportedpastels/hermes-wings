//! Decides when the Files and Review tools read the gateway again.
//!
//! Nothing is read on a short timer. A read follows something that may have changed files: a tool
//! call of the agent, the end of a turn, an action in the panel, a notification from this
//! computer's own file system, or returning to the window. The gateway does not announce changes
//! made by other programs, so a folder that cannot be watched from here is also checked once in a
//! while, only as long as it is on screen.
//!
//! Events that arrive during a read lead to at most one more read after it. While a tool is hidden
//! nothing is read; what was missed is read once when it is shown again.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{Subscription, Task, Window};
use wings_platform::dir_watch::DirWatch;
use wings_protocol::core::chat::workspace_changes::Changed;

use super::files::api::relative_to;
use super::{Cx, Tool, Ws, files, is_local, review, state};
use crate::globals::ProtocolClientGlobal;
use crate::live_bridge::run_off_thread;
use crate::workspace::ConnectionMode;

/// Least time between two reads that events asked for.
pub(super) const READ_GAP: Duration = Duration::from_secs(1);
/// How often a folder that cannot be watched is checked, and how old what is shown may be when a
/// hidden tool comes back.
pub(super) const SLOW_CHECK: Duration = Duration::from_secs(60);
/// Returning to the window reads again only when the last read is older than this.
pub(super) const RETURN_GAP: Duration = Duration::from_secs(10);
/// How long notifications are collected, as one save is often several.
const SETTLE: Duration = Duration::from_millis(250);
/// Most folders watched at once.
const MAX_WATCHED: usize = 40;

/// What may be out of date.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Stale {
    pub(super) everything: bool,
    /// Nothing is known to have changed; it has only been a while.
    pub(super) routine: bool,
    /// Folders whose contents changed, with `/` separators.
    pub(super) dirs: HashSet<String>,
    /// Only the repository's own records changed: a commit, or staging.
    pub(super) git: bool,
}

impl Stale {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
    pub(super) fn covers(&self, dir: &str) -> bool {
        self.everything || self.routine || self.dirs.contains(&plain(dir))
    }
    pub(super) fn add(&mut self, more: &Self) {
        self.everything |= more.everything;
        self.routine |= more.routine;
        self.git |= more.git;
        self.dirs.extend(more.dirs.iter().cloned());
    }
}

/// One spelling for a folder, whichever separators it arrived with.
pub(super) fn plain(dir: &str) -> String {
    let path = dir.replace('\\', "/");
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        path
    } else {
        trimmed.to_owned()
    }
}

/// The folder holding `path`.
pub(super) fn parent(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit_once(['/', '\\'])
        .map_or("", |(dir, _)| dir)
}

/// One tool's place in the schedule.
#[derive(Default)]
struct Track {
    stale: Stale,
    read_at: Option<Instant>,
}

/// Folders watched on this computer.
struct Local {
    dirs: Vec<String>,
    /// Every folder is being watched, so no slow check is needed.
    works: Rc<Cell<bool>>,
    /// Folders reported and not looked at yet, with the time.
    hits: HashMap<PathBuf, Instant>,
    settle: Option<Task<()>>,
    _task: Task<()>,
}

#[derive(Default)]
pub(crate) struct Freshness {
    files: Track,
    review: Track,
    /// The change counter last seen in each chat, by view.
    seen: HashMap<u64, u64>,
    turn_running: bool,
    /// The connection the shown data came from.
    generation: Option<u64>,
    shown: Option<Tool>,
    local: Option<Local>,
    /// Git's records as last seen here: `index` and `HEAD`.
    git_stamp: Option<GitStamp>,
    wake: Option<Task<()>>,
    slow: Option<Task<()>>,
    window: Option<[Subscription; 2]>,
}

type GitStamp = [Option<(std::time::SystemTime, u64)>; 2];

impl Freshness {
    fn track(&mut self, tool: Tool) -> Option<&mut Track> {
        match tool {
            Tool::Files => Some(&mut self.files),
            Tool::Review => Some(&mut self.review),
            Tool::Terminal | Tool::Artifact => None,
        }
    }
    fn mark(&mut self, stale: &Stale) {
        self.files.stale.add(stale);
        self.review.stale.add(stale);
    }
    /// Whether this computer reports changes to the folders on screen.
    #[cfg(test)]
    pub(super) fn is_watching(&self) -> bool {
        self.local.as_ref().is_some_and(|l| l.works.get())
    }
    pub(super) fn mark_files(&mut self, stale: &Stale) {
        self.files.stale.add(stale);
    }
    /// No tool that reads files is on screen, so nothing is followed.
    pub(super) fn hide(&mut self) {
        (self.shown, self.local) = (None, None);
    }
    /// Forgets a tool's schedule: its folder changed and everything is read anew.
    pub(super) fn restart(&mut self, tool: Tool, now: Instant) {
        if let Some(track) = self.track(tool) {
            *track = Track {
                stale: Stale::default(),
                read_at: Some(now),
            };
            self.shown = Some(tool);
        }
    }
}

/// Whether `tool` is on screen and its gateway can answer.
fn is_shown(ws: &Ws, tool: Tool, window: &Window) -> bool {
    ws.browser_pane.tools.front() == Some(tool)
        && ws.shell.active_nav.is_native()
        && window.visibility().is_visible()
        && ws.connection_mode == ConnectionMode::Connected
}

/// Notes that a read of everything the tool shows is starting.
pub(super) fn note_read(ws: &mut Ws, tool: Tool, cx: &Cx<'_>) {
    let now = cx.background_executor().now();
    if let Some(track) = state(ws).fresh.track(tool) {
        track.stale = Stale::default();
        track.read_at = Some(now);
    }
}

/// Reports a change the user made in the panel; the tool on screen reads it at once.
pub(super) fn changed(ws: &mut Ws, stale: &Stale, cx: &mut Cx<'_>) {
    let fresh = &mut state(ws).fresh;
    fresh.mark(stale);
    (fresh.files.read_at, fresh.review.read_at) = (None, None);
    cx.notify();
}

/// Reads whatever is due. Runs for every frame `tool` is in front.
pub(super) fn sync(ws: &mut Ws, tool: Tool, window: &mut Window, cx: &mut Cx<'_>) {
    watch_window(ws, window, cx);
    if !is_shown(ws, tool, window) {
        state(ws).fresh.shown = None;
        return;
    }
    let now = cx.background_executor().now();
    note_events(ws, tool, now, cx);
    watch_folders(ws, tool, cx);
    if state(ws).fresh.slow.is_none() {
        start_slow_check(ws, window, cx);
    }
    let reading = match tool {
        Tool::Files => files::is_reading(ws),
        Tool::Review => review::is_reading(ws),
        Tool::Terminal | Tool::Artifact => true,
    };
    let Some(track) = state(ws).fresh.track(tool).filter(|_| !reading) else {
        return;
    };
    if track.stale.is_empty() {
        return;
    }
    let since = track.read_at.map(|at| now.saturating_duration_since(at));
    if let Some(left) = since
        .and_then(|s| READ_GAP.checked_sub(s))
        .filter(|d| !d.is_zero())
    {
        // Too soon after the last read: come back once, for everything marked by then.
        if state(ws).fresh.wake.is_none() {
            let wake = cx.spawn(async move |weak, cx| {
                cx.background_executor().timer(left).await;
                let _ = weak.update(cx, |ws, cx| {
                    state(ws).fresh.wake = None;
                    cx.notify();
                });
            });
            state(ws).fresh.wake = Some(wake);
        }
        return;
    }
    let stale = std::mem::take(&mut track.stale);
    let done = match tool {
        Tool::Files => files::read_stale(ws, &stale, cx),
        Tool::Review => review::read_stale(ws, &stale, cx),
        Tool::Terminal | Tool::Artifact => true,
    };
    if let Some(track) = state(ws).fresh.track(tool) {
        if done {
            track.read_at = Some(now);
        } else {
            track.stale.add(&stale);
        }
    }
}

/// Collects what happened since the last frame.
fn note_events(ws: &mut Ws, tool: Tool, now: Instant, cx: &Cx<'_>) {
    let everything = Stale {
        everything: true,
        ..Stale::default()
    };
    let (busy, generation) = (ws.workspace.composer.busy, ws.live.connection_generation);
    let local = is_local(ws);
    let root = ws.browser_pane.tools.scope().and_then(|c| c.cwd.clone());
    let changes = tool_changes(ws, root.as_deref().unwrap_or_default(), cx);
    let fresh = &mut state(ws).fresh;
    if let Some(changes) = changes {
        fresh.mark(&Stale {
            everything: changes.everything,
            dirs: changes.dirs.iter().map(|d| plain(d)).collect(),
            ..Stale::default()
        });
    }
    // The end of a turn covers what no tool call announced, such as a subagent's work.
    if std::mem::replace(&mut fresh.turn_running, busy) && !busy {
        fresh.mark(&everything);
    }
    // A new connection may have missed events.
    if fresh
        .generation
        .replace(generation)
        .is_some_and(|g| g != generation)
    {
        fresh.mark(&everything);
    }
    // Folders here are followed only while they are shown; elsewhere a recent answer will do.
    let limit = if local { Duration::ZERO } else { SLOW_CHECK };
    if fresh.shown.replace(tool) != Some(tool)
        && let Some(track) = fresh.track(tool)
        && track
            .read_at
            .is_some_and(|at| now.saturating_duration_since(at) >= limit)
    {
        track.stale.everything = true;
    }
}

/// Changes made by the agents of every open chat working in or around `root`.
fn tool_changes(ws: &mut Ws, root: &str, cx: &Cx<'_>) -> Option<Changed> {
    let client = &cx.try_global::<ProtocolClientGlobal>()?.0;
    let seen = &mut state(ws).fresh.seen;
    let mut out = Changed::default();
    for tab in &client.tabs {
        let changes = &tab.chat.workspace_changes;
        let before = seen.insert(tab.view_id, changes.revision());
        let cwd = tab.chat.cwd.as_deref().unwrap_or(root);
        let near = relative_to(root, cwd).is_some() || relative_to(cwd, root).is_some();
        // A chat seen for the first time is only counted from here on.
        if let Some(more) = before.filter(|_| near).and_then(|b| changes.since(b)) {
            out.everything |= more.everything;
            out.dirs.extend(more.dirs);
        }
    }
    seen.retain(|view, _| client.tabs.iter().any(|t| t.view_id == *view));
    (out != Changed::default()).then_some(out)
}

/// Marks what is shown as old when the user comes back to the window after a while.
fn watch_window(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if state(ws).fresh.window.is_some() {
        return;
    }
    let returned = |ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>| {
        if !window.is_window_active() || !window.visibility().is_visible() {
            return;
        }
        let now = cx.background_executor().now();
        let fresh = &mut state(ws).fresh;
        let watched = fresh.local.as_ref().is_some_and(|l| l.works.get());
        for tool in [Tool::Files, Tool::Review] {
            // Watched folders are already up to date. Review also shows edits inside files, which
            // not every system reports.
            let known = watched && tool == Tool::Files;
            if let Some(track) = fresh.track(tool).filter(|_| !known) {
                let old = |at| now.saturating_duration_since(at) >= RETURN_GAP;
                track.stale.everything |= track.read_at.is_some_and(old);
            }
        }
        cx.notify();
    };
    let watch = [
        cx.observe_window_activation(window, returned),
        cx.observe_window_visibility(window, |_, _, _, cx| cx.notify()),
    ];
    state(ws).fresh.window = Some(watch);
}

fn start_slow_check(ws: &mut Ws, window: &Window, cx: &mut Cx<'_>) {
    let task = cx.spawn_in(window, async move |weak, cx| {
        loop {
            cx.background_executor().timer(SLOW_CHECK).await;
            let alive = weak.update_in(cx, |ws, window, cx| {
                let tool = ws.browser_pane.tools.front();
                let Some(tool) = tool.filter(|t| is_shown(ws, *t, window)) else {
                    return;
                };
                let now = cx.background_executor().now();
                let fresh = &mut state(ws).fresh;
                if fresh.local.as_ref().is_some_and(|l| l.works.get()) {
                    return;
                }
                let old = |at| now.saturating_duration_since(at) >= SLOW_CHECK;
                if let Some(track) = fresh.track(tool)
                    && track.read_at.is_none_or(old)
                {
                    track.stale.routine = true;
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        }
    });
    state(ws).fresh.slow = Some(task);
}

/// Watches the folders on screen when they are on this computer.
fn watch_folders(ws: &mut Ws, tool: Tool, cx: &mut Cx<'_>) {
    let mut dirs = Vec::new();
    if is_local(ws) {
        dirs = match tool {
            Tool::Files => files::shown_dirs(ws),
            _ => review::shown_dirs(ws),
        };
        dirs.truncate(MAX_WATCHED);
    }
    let fresh = &mut state(ws).fresh;
    if fresh
        .local
        .as_ref()
        .map_or(dirs.is_empty(), |l| l.dirs == dirs)
    {
        return;
    }
    let mut old = fresh.local.take();
    if dirs.is_empty() {
        return;
    }
    let hits = old.as_mut().map(|l| std::mem::take(&mut l.hits));
    let hits = hits.unwrap_or_default();
    let works = Rc::new(Cell::new(false));
    let (wanted, ok) = (dirs.clone(), Rc::clone(&works));
    let task = cx.spawn(async move |weak, cx| {
        let (tx, changes) = async_channel::unbounded::<PathBuf>();
        let started = run_off_thread("wings-watch-start", move || {
            let git = wanted.first().and_then(|root| git_dir(Path::new(root)));
            let mut paths: Vec<PathBuf> = wanted.iter().map(PathBuf::from).collect();
            paths.extend(git.clone());
            let watch = DirWatch::start(&paths, move |dir| {
                let _ = tx.try_send(dir.to_path_buf());
            });
            let stamp = git.as_deref().map(git_stamp);
            (watch, git, stamp)
        });
        let started = started.await;
        // Until now the folders shown before were still being watched, so nothing slips through.
        drop(old);
        let Some((Some(_watch), git, stamp)) = started else {
            return;
        };
        ok.set(true);
        let _ = weak.update(cx, |ws, _| {
            let fresh = &mut state(ws).fresh;
            if stamp.is_some() {
                let moved = fresh.git_stamp.is_some() && fresh.git_stamp != stamp;
                fresh.git_stamp = stamp;
                fresh.files.stale.git |= moved;
                fresh.review.stale.git |= moved;
            }
        });
        while let Ok(dir) = changes.recv().await {
            let alive = weak.update(cx, |ws, cx| note_hit(ws, dir, git.as_ref(), cx));
            if alive.is_err() {
                break;
            }
        }
    });
    state(ws).fresh.local = Some(Local {
        dirs,
        works,
        settle: (!hits.is_empty()).then(|| settle(None, cx)),
        hits,
        _task: task,
    });
}

/// Notes when a folder was reported, and looks at everything reported once it has been quiet for
/// a moment.
fn note_hit(ws: &mut Ws, dir: PathBuf, git: Option<&PathBuf>, cx: &mut Cx<'_>) {
    let now = cx.background_executor().now();
    let Some(local) = state(ws).fresh.local.as_mut() else {
        return;
    };
    local.hits.insert(dir, now);
    if local.settle.is_none() {
        local.settle = Some(settle(git.cloned(), cx));
    }
}

fn settle(git: Option<PathBuf>, cx: &mut Cx<'_>) -> Task<()> {
    cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(SETTLE).await;
        let hits = weak.update(cx, |ws, _| {
            let local = state(ws).fresh.local.as_mut();
            local.map(|l| std::mem::take(&mut l.hits))
        });
        let Ok(Some(mut hits)) = hits else { return };
        let in_git = git.clone().filter(|g| hits.remove(g).is_some());
        let stamp = match in_git {
            Some(dir) => run_off_thread("wings-watch-git", move || git_stamp(&dir)).await,
            None => None,
        };
        let _ = weak.update(cx, |ws, cx| {
            note_local(ws, &hits, stamp, cx);
            // Letting go of this task stops it, so that is the last thing it does.
            if let Some(local) = state(ws).fresh.local.as_mut() {
                let more = !local.hits.is_empty();
                local.settle = more.then(|| settle(git, cx));
            }
        });
    })
}

fn note_local(
    ws: &mut Ws,
    hit: &HashMap<PathBuf, Instant>,
    stamp: Option<GitStamp>,
    cx: &mut Cx<'_>,
) {
    let (mut tree, mut review) = (Stale::default(), Stale::default());
    for (dir, at) in hit {
        let Some(dir) = dir.to_str() else { continue };
        // The agent's own edits are usually read before their notification arrives.
        if !files::was_read_after(ws, dir, *at) {
            tree.dirs.insert(plain(dir));
        }
        if !review::was_read_after(ws, *at) {
            review.dirs.insert(plain(dir));
        }
    }
    let fresh = &mut state(ws).fresh;
    // Asking for the status touches this folder too, so only a real change counts.
    if stamp.is_some() && fresh.git_stamp != stamp {
        fresh.git_stamp = stamp;
        (tree.git, review.git) = (true, true);
    }
    if !(tree.is_empty() && review.is_empty()) {
        fresh.files.stale.add(&tree);
        fresh.review.stale.add(&review);
        cx.notify();
    }
}

/// The folder holding the repository's records, following the pointer file a worktree uses.
fn git_dir(inside: &Path) -> Option<PathBuf> {
    let dot = inside.ancestors().map(|d| d.join(".git"));
    let dot = dot.into_iter().find(|p| p.exists())?;
    if dot.is_dir() {
        return Some(dot);
    }
    let size = dot.metadata().ok()?.len();
    let text = (size < 8_192).then(|| std::fs::read_to_string(&dot).ok())??;
    let dir = dot
        .parent()?
        .join(text.trim().strip_prefix("gitdir:")?.trim());
    dir.is_dir().then_some(dir)
}

fn git_stamp(dir: &Path) -> GitStamp {
    ["index", "HEAD"].map(|name| {
        let meta = dir.join(name).metadata().ok()?;
        Some((meta.modified().ok()?, meta.len()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::right_panel::test_gateway::Dir;

    #[test]
    fn folders_are_compared_in_one_spelling() {
        let stale = Stale {
            dirs: HashSet::from([plain("C:\\w\\src\\")]),
            ..Stale::default()
        };
        assert!(stale.covers("C:/w/src") && !stale.covers("C:/w"));
        assert_eq!(plain("/"), "/");
        assert_eq!(parent("/w/src/"), "/w");
        assert_eq!(parent("C:\\w\\a"), "C:\\w");
    }

    #[test]
    fn repository_records_are_found_and_compared() {
        let dir = Dir::new();
        dir.write("src/a", "1");
        assert_eq!(git_dir(&dir.0), None);
        dir.commit_all();
        let found = git_dir(&dir.0.join("src")).expect("repository");
        assert_eq!(found, dir.0.join(".git"));
        let before = git_stamp(&found);
        assert_eq!(before, git_stamp(&found));
        dir.write("src/b", "2");
        dir.git(&["add", "-A"]);
        assert_ne!(before, git_stamp(&found));
        dir.git(&["worktree", "add", "-q", "tree"]);
        // Git writes the real path, which Windows can spell differently from the one given.
        let linked = git_dir(&dir.0.join("tree")).expect("worktree");
        let real = |path: &Path| path.canonicalize().expect("canonical");
        assert_eq!(real(&linked), real(&dir.0.join(".git/worktrees/tree")));
    }
}
