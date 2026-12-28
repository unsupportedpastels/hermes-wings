//! Which window shows which tab, and the tabs that come back after a restart.
//!
//! All windows share one connection and one list of chats. The first window is the main one: it
//! shows every tab no other window has, plus tabs explicitly retained when opened in a new window.
//! Any other window shows only its own.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;
use wings_ui::scale::px;

use gpui::{App, BorrowAppContext, Context, EntityId, Global, Window, WindowHandle, WindowId};
use wings_protocol::core::saved_tabs::SavedTab;
use wings_protocol::core::{Client, Phase};
use wings_shell::model::TabDrop;

use crate::bootstrap::agent_window;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{focus_view_guard, redraw_windows, restore_view_guard};
use crate::tabs_file::{self, Gateways, SavedWindow};
use crate::window_bounds::SavedWindowBounds;
use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;

const SAVE_DELAY: Duration = Duration::from_millis(400);

struct Entry {
    window: EntityId,
    /// Secondary: strip tabs. Main: tabs retained despite sharing.
    own: HashSet<u64>,
    released: HashMap<String, u64>,
    shown: Option<u64>,
    stale: bool,
    saved: SavedWindow,
}

#[derive(Default)]
struct WindowTabs {
    /// In opening order; the first is the main window.
    windows: Vec<Entry>,
    pending_share: HashSet<u64>,
    /// The gateway whose tabs are open. Nothing is saved before its tabs came back.
    gateway: Option<String>,
    launched: bool,
    file: Option<Gateways>,
    path: Option<PathBuf>,
    written: String,
    save_seq: u64,
}

impl Global for WindowTabs {}

impl WindowTabs {
    fn index_of(&self, window: EntityId) -> Option<usize> {
        self.windows.iter().position(|e| e.window == window)
    }

    fn at(&mut self, window: EntityId) -> usize {
        if let Some(at) = self.index_of(window) {
            return at;
        }
        self.windows.push(Entry {
            window,
            own: HashSet::new(),
            released: HashMap::new(),
            shown: None,
            stale: false,
            saved: SavedWindow::default(),
        });
        self.windows.len() - 1
    }

    fn holds(&self, at: usize, view: u64) -> bool {
        self.windows[at].own.contains(&view)
            || (at == 0 && self.windows[1..].iter().all(|e| !e.own.contains(&view)))
    }

    fn other_holds(&self, at: usize, view: u64) -> bool {
        (0..self.windows.len()).any(|i| i != at && self.holds(i, view))
    }

    /// Drops redundant explicit main-window retention once no secondary holds a view.
    fn prune_main(&mut self) {
        if let Some((main, rest)) = self.windows.split_first_mut() {
            main.own.retain(|v| rest.iter().any(|e| e.own.contains(v)));
        }
    }

    /// Makes `view` a tab of `window` alone. `true` when another window held it.
    fn give(&mut self, view: u64, window: EntityId) -> bool {
        let to = self.at(window);
        let moves = (0..self.windows.len()).any(|at| at != to && self.holds(at, view));
        for (at, entry) in self.windows.iter_mut().enumerate() {
            entry.own.remove(&view);
            if at == to {
                entry.released.retain(|_, v| *v != view);
                let _ = (at > 0).then(|| entry.own.insert(view));
            }
        }
        moves
    }

    /// Adds `view` to `window` without removing it from any window that already holds it.
    fn share_with(&mut self, view: u64, window: EntityId) {
        let to = self.at(window);
        self.windows[to].released.retain(|_, v| *v != view);
        if to > 0 && self.windows[1..].iter().all(|e| !e.own.contains(&view)) {
            self.windows[0].own.insert(view);
        }
        if to > 0 || self.windows[1..].iter().any(|e| e.own.contains(&view)) {
            self.windows[to].own.insert(view);
        }
        self.prune_main();
    }

    /// The tabs `at` leaves to other windows.
    fn elsewhere(&self, at: usize, open: impl Iterator<Item = u64>) -> HashSet<u64> {
        if at == 0 {
            let keep = &self.windows[0].own;
            return self.windows[1..]
                .iter()
                .flat_map(|e| e.own.iter().copied())
                .filter(|view| !keep.contains(view))
                .collect();
        }
        open.filter(|view| !self.windows[at].own.contains(view))
            .collect()
    }

    fn file(&mut self) -> &mut Gateways {
        if self.path.is_none() {
            self.path = tabs_file::default_path();
        }
        let path = self.path.as_deref();
        self.file
            .get_or_insert_with(|| path.map(tabs_file::load).unwrap_or_default())
    }
}

fn global(cx: &mut App) -> &mut WindowTabs {
    cx.default_global::<WindowTabs>()
}

/// Uses `path` for the saved tabs, in place of the default file that tests never touch.
#[cfg(test)]
pub(crate) fn use_file(path: &std::path::Path, cx: &mut App) {
    let state = global(cx);
    (state.path, state.file) = (Some(path.to_path_buf()), None);
}

/// Works out which tabs this window's strip leaves out. A tab that was just brought up here,
/// from the sidebar or a notification, moves here.
pub(crate) fn before_projection(ws: &mut Ws, cx: &mut Context<Ws>) {
    let own = cx.entity_id();
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return;
    };
    let online = client.phase == Phase::Online;
    let shown = client.tabs.get(client.selected).map(|t| t.view_id);
    let open: Vec<u64> = client.tabs.iter().map(|t| t.view_id).collect();
    let state = global(cx);
    let at = state.at(own);
    let before = std::mem::replace(&mut state.windows[at].shown, shown);
    let gone_before = before.is_some_and(|b| !open.contains(&b));
    let came = shown.filter(|_| before.is_some() && !gone_before && before != shown);
    let moved = came.is_some_and(|view| {
        if state.holds(at, view) {
            false
        } else if state.windows[at].released.values().any(|&v| v == view) {
            state.share_with(view, own);
            false
        } else {
            state.give(view, own)
        }
    });
    let mut stale = false;
    for (i, entry) in state.windows.iter_mut().enumerate() {
        let had = entry.own.len();
        entry.own.retain(|view| open.contains(view));
        entry.released.retain(|_, view| open.contains(view));
        let lost = entry.shown.take_if(|v| !open.contains(v)).is_some() || entry.own.len() != had;
        entry.stale |= i != at && lost;
        stale |= online && i != at && std::mem::take(&mut entry.stale);
    }
    state.pending_share.retain(|view| open.contains(view));
    state.prune_main();
    let stray = at > 0 && gone_before && shown.is_some_and(|s| !state.holds(at, s));
    state.windows[at].stale |= stray;
    let own_stray = online && std::mem::take(&mut state.windows[at].stale);
    let recover = stale || own_stray;
    ws.live.tabs_elsewhere = state.elsewhere(at, open.into_iter());
    if moved || recover || (!online && stray) {
        redraw_windows((!own_stray).then_some(own), recover, cx);
    }
}

/// Makes `view` a tab of this window alone.
pub(crate) fn claim(view: u64, cx: &mut Context<Ws>) {
    let own = cx.entity_id();
    if global(cx).give(view, own) {
        redraw_windows(Some(own), false, cx);
    }
}

pub(crate) fn set_pending_share(own: EntityId, view: Option<u64>, share: bool, cx: &mut App) {
    let s = global(cx);
    let _ = s.at(own);
    let Some(v) = view else { return };
    let _ = if share {
        s.pending_share.insert(v)
    } else {
        s.pending_share.remove(&v)
    };
}

pub(crate) fn attach_new_window(view: u64, was_open: bool, cx: &mut Context<Ws>) {
    if was_open && global(cx).pending_share.remove(&view) {
        let own = cx.entity_id();
        global(cx).share_with(view, own);
        redraw_windows(Some(own), false, cx);
    } else {
        claim(view, cx);
    }
}

pub(crate) fn view_held(id: EntityId, view: u64, other: bool, cx: &App) -> bool {
    cx.try_global::<WindowTabs>().is_some_and(|s| {
        s.index_of(id)
            .is_some_and(|at| (other && s.other_holds(at, view)) || (!other && s.holds(at, view)))
    })
}

pub(crate) fn insert_secondary_view(id: EntityId, view: u64, cx: &mut App) {
    let s = global(cx);
    let at = s.at(id);
    let _ = (at > 0).then(|| s.windows[at].own.insert(view));
}

pub(crate) fn secondary_holders(view: u64, cx: &App) -> Vec<EntityId> {
    let kept = |e: &Entry| (e.own.contains(&view) || e.shown == Some(view)).then_some(e.window);
    cx.try_global::<WindowTabs>().map_or_else(Vec::new, |s| {
        s.windows.iter().skip(1).filter_map(kept).collect()
    })
}

pub(crate) fn release(view: u64, tab_id: &str, cx: &mut Context<Ws>) -> bool {
    let (own, s) = (cx.entity_id(), global(cx));
    let at = s.at(own);
    s.other_holds(at, view)
        .then(|| {
            s.windows[at].own.remove(&view);
            s.windows[at].released.insert(tab_id.to_owned(), view);
            s.prune_main();
        })
        .is_some()
}

pub(crate) fn reattach_shared(tab_id: &str, cx: &mut Context<Ws>) -> Option<u64> {
    let (own, s) = (cx.entity_id(), global(cx));
    let at = s.index_of(own)?;
    let view = s.windows[at].released.remove(tab_id)?;
    let held = s.holds(at, view);
    if held || cx.try_global::<Pcg>()?.0.index_of(view).is_none() {
        return None;
    }
    global(cx).share_with(view, own);
    Some(view)
}

/// Restores the tabs of a gateway that just came online, and keeps the file current.
/// `true` when a restore was scheduled.
pub(crate) fn after_sync(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) -> bool {
    let own = cx.entity_id();
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return false;
    };
    let Some(url) = client.gateway_url().map(str::to_owned) else {
        return false;
    };
    // Also while a chat of another machine is in front.
    if client.home_phase() != Phase::Online {
        return false;
    }
    let ready = client.resume_last_session.is_some() && !client.agent_profiles().is_empty();
    let state = global(cx);
    let at = state.at(own);
    if state.gateway.as_ref() == Some(&url) {
        record(ws, own, window, cx);
        return false;
    }
    if at != 0 || !ready {
        return false;
    }
    state.gateway = Some(url.clone());
    let launch = !std::mem::replace(&mut state.launched, true) && state.windows.len() == 1;
    let mut saved = state
        .file()
        .get(&url)
        .cloned()
        .unwrap_or_default()
        .into_iter();
    let main = saved.next().filter(|w| !w.tabs.is_empty());
    let others: Vec<SavedWindow> = saved.filter(|w| launch && !w.tabs.is_empty()).collect();
    let (restores, found) = (main.is_some(), main.is_some() || !others.is_empty());
    let early = crate::resume_last::early_chat(cx);
    if found {
        // This runs inside a sync, so the tabs open right after it.
        cx.defer_in(window, move |ws, window, cx| {
            if let Some(main) = main {
                ws.flush_live_draft_now(cx);
                let pins = restore(&main, early.as_deref(), launch, cx);
                ws.shell.pinned_tab_ids.extend(pins);
                ws.sync_live_after(window, cx);
            }
            for other in others {
                agent_window::open_saved(other, cx);
            }
        });
    }
    restores
}

/// Opens saved tabs behind the open ones, and shows the front one when `show` is set, the user
/// has not started anything and wants the last chat back. Returns the ids to pin.
fn restore(saved: &SavedWindow, early: Option<&str>, show: bool, cx: &mut App) -> Vec<String> {
    cx.update_global::<Pcg, _>(|g, _| {
        let client = &mut g.0;
        if let Some(id) = early {
            client.settle_early_chat(id);
        }
        let first = client.tabs.get(client.selected).map(|t| t.view_id);
        let untouched = client.chat.id.is_empty() && client.chat.stored.is_empty();
        let untouched = untouched && !client.has_draft() && client.tabs.len() == 1;
        let mut views = client.restore_tabs(&saved.tabs);
        // The last chat may be open already: it goes back to its place among the others.
        let known = client.tabs.get(client.selected).and_then(|t| {
            let same = |s: &SavedTab| s.agent == t.profile && t.owns_session(&s.chat);
            saved.tabs.iter().position(same)
        });
        if let (Some(at), Some(first)) = (known, first) {
            views[at] = Some(first);
            let next = views[at + 1..].iter().copied().flatten().next();
            client.reorder_tabs(&[first], next);
        }
        if untouched && views.iter().any(Option::is_some) {
            // The empty chat goes when the front tab is shown, and to the end when it is not.
            let front = saved.front.and_then(|at| views.get(at).copied().flatten());
            let front = front.or_else(|| views.iter().copied().flatten().next());
            if show && client.resume_last_session == Some(true) {
                if let Some(at) = front.and_then(|v| client.index_of(v)) {
                    client.select(at);
                }
                if client.tabs.get(client.selected).map(|t| t.view_id) != first
                    && let Some(at) = first.and_then(|v| client.index_of(v))
                {
                    client.close(at);
                }
            } else if let Some(first) = first {
                client.reorder_tabs(&[first], None);
            }
        }
        let pin = |at: &usize| {
            let view = views.get(*at).copied().flatten()?;
            let tab = client.tabs.iter().find(|t| t.view_id == view)?;
            Some(crate::live_project::tab_stable_key(tab))
        };
        saved.pinned.iter().filter_map(pin).collect()
    })
}

/// Fills a second window with its saved tabs. The other windows keep the tab they show.
pub(crate) fn fill(ws: &mut Ws, saved: &SavedWindow, window: &mut Window, cx: &mut Context<Ws>) {
    let own = cx.entity_id();
    let (prev, views, pins, shown) = cx.update_global::<Pcg, _>(|g, _| {
        let client = &mut g.0;
        let prev = client.tabs.get(client.selected).map(|t| t.view_id);
        let views = client.restore_tabs(&saved.tabs);
        let front = saved.front.and_then(|at| views.get(at).copied().flatten());
        let front = front.or_else(|| views.iter().copied().flatten().next());
        match front.and_then(|v| client.index_of(v)) {
            Some(at) if client.resume_last_session == Some(true) => client.select(at),
            _ => client.new_tab(),
        }
        let key = |view: u64| {
            let tab = client.tabs.iter().find(|t| t.view_id == view);
            tab.map(crate::live_project::tab_stable_key)
        };
        let pinned = saved.pinned.iter();
        let pins: Vec<String> = pinned
            .filter_map(|at| key(views.get(*at).copied().flatten()?))
            .collect();
        let shown = client.tabs.get(client.selected).map(|t| t.view_id);
        (prev, views, pins, shown)
    });
    let state = global(cx);
    for view in views.into_iter().flatten().chain(shown) {
        state.give(view, own);
    }
    ws.shell.pinned_tab_ids.extend(pins);
    show_apart(ws, prev, window, cx);
}

/// Shows the selected tab here and hands `prev` back to the window that had it.
pub(crate) fn show_apart(
    ws: &mut Ws,
    prev: Option<u64>,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    ws.live.last_timeline_rev = None;
    ws.live_draft = None;
    ws.sync_live_after(window, cx);
    let generation = ws.live.connection_generation;
    let client = &cx.global::<Pcg>().0;
    if let Some(tab) = client.tabs.get(client.selected) {
        ws.live_draft = Some((generation, tab.view_id, tab.draft.clone()));
    }
    ws.live.multi_window_pinned = true;
    cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
}

/// Keeps the file current after a change made here, once the saved tabs are open.
pub(crate) fn keep(ws: &Ws, window: &Window, cx: &mut Context<Ws>) {
    if current(cx) {
        record(ws, cx.entity_id(), window, cx);
    }
}

/// Whether the open tabs are those of the connected gateway.
fn current(cx: &App) -> bool {
    let url = cx.try_global::<Pcg>().and_then(|g| g.0.gateway_url());
    let open = cx.try_global::<WindowTabs>();
    url.is_some() && open.is_some_and(|w| w.gateway.as_deref() == url)
}

/// Notes what a window shows now. `false` when nothing changed.
fn note(ws: &Ws, own: EntityId, window: &Window, cx: &mut App) -> bool {
    if cx.global::<Pcg>().0.has_unnamed_drafts() {
        cx.update_global::<Pcg, _>(|g, _| g.0.name_unsent_drafts());
    }
    let bounds = SavedWindowBounds::from_valid_window_bounds(window.window_bounds());
    let saved = snapshot(ws, bounds, &cx.global::<Pcg>().0);
    let state = global(cx);
    let at = state.at(own);
    let splits = state.windows[at].saved.splits.take();
    let next = SavedWindow { splits, ..saved };
    let changed = state.windows[at].saved != next;
    state.windows[at].saved = next;
    changed
}

fn record(ws: &Ws, own: EntityId, window: &Window, cx: &mut Context<Ws>) {
    if !note(ws, own, window, cx) {
        return;
    }
    let state = global(cx);
    state.save_seq += 1;
    let seq = state.save_seq;
    cx.spawn(async move |_, cx| {
        cx.background_executor().timer(SAVE_DELAY).await;
        cx.update(|cx| {
            if global(cx).save_seq == seq
                && let Some((path, text)) = to_write(cx)
            {
                cx.background_executor()
                    .spawn(async move { tabs_file::save(&path, &text) })
                    .detach();
            }
        });
    })
    .detach();
}

fn snapshot(ws: &Ws, bounds: Option<SavedWindowBounds>, client: &Client) -> SavedWindow {
    let mut saved = SavedWindow {
        bounds,
        ..SavedWindow::default()
    };
    for tab in ws.shell.visual_tabs() {
        let view = ws.live.tab_view_ids.get(&tab.id);
        let open = client.tabs.iter().find(|t| Some(&t.view_id) == view);
        let Some(mut keep) = open.and_then(|t| t.to_saved()) else {
            continue;
        };
        // A new chat is named after its text, which may not come back.
        if keep.title.is_empty() && !keep.chat.is_empty() {
            keep.title.clone_from(&tab.title);
        }
        if tab.active {
            saved.front = Some(saved.tabs.len());
        }
        if ws.shell.is_tab_pinned(tab) {
            saved.pinned.push(saved.tabs.len());
        }
        saved.tabs.push(keep);
    }
    saved
}

fn to_write(cx: &mut App) -> Option<(PathBuf, String)> {
    let state = global(cx);
    let url = state.gateway.clone()?;
    let windows: Vec<SavedWindow> = state.windows.iter().map(|e| e.saved.clone()).collect();
    state.file().insert(url, windows);
    let text = tabs_file::serialize(state.file());
    if text == state.written {
        return None;
    }
    state.written.clone_from(&text);
    Some((state.path.clone()?, text))
}

/// Writes the tabs now, with every window's last size and place. For quitting.
pub fn flush(cx: &mut App) {
    if !cx.has_global::<WindowTabs>() {
        return;
    }
    if current(cx) {
        for handle in handles(cx) {
            let _ = handle.update(cx, |ws, window, cx| note(ws, cx.entity_id(), window, cx));
        }
    }
    if let Some((path, text)) = to_write(cx) {
        let _ = tabs_file::save(&path, &text);
    }
}

pub(crate) fn handles(cx: &App) -> Vec<WindowHandle<Ws>> {
    let windows = cx.windows().into_iter();
    windows.filter_map(|w| w.downcast::<Ws>()).collect()
}

/// A window that closes while others stay open takes its tabs along. Chats that are working or
/// wait for an answer move to the main window. The last window keeps its tabs for the next start.
pub(crate) fn window_closing(window: &mut Window, cx: &mut App) {
    let Some(ws) = window.root::<Ws>().flatten() else {
        return;
    };
    let own = ws.entity_id();
    wings_shell::tab_drag::forget(window.window_handle().window_id(), cx);
    if !cx.has_global::<WindowTabs>() || !cx.has_global::<Pcg>() {
        return;
    }
    let state = global(cx);
    let Some(at) = state.windows.iter().position(|e| e.window == own) else {
        return;
    };
    if state.windows.len() < 2 {
        if current(cx) {
            ws.update(cx, |ws, cx| note(ws, own, window, cx));
        }
        global(cx).windows.clear();
        return;
    }
    let tabs = &cx.global::<Pcg>().0.tabs;
    let open: Vec<u64> = tabs.iter().map(|t| t.view_id).collect();
    let state = global(cx);
    let to_close: Vec<u64> = open
        .into_iter()
        .filter(|v| {
            let owned = |i: usize| state.windows[i].own.contains(v);
            !(0..state.windows.len()).any(|i| i != at && owned(i)) && (at == 0 || owned(at))
        })
        .collect();
    state.windows.remove(at);
    let stays = state.windows.iter().find_map(|e| e.shown);
    state.prune_main();
    state.save_seq += 1;
    cx.update_global::<Pcg, _>(|g, _| {
        if let Some(stays) = stays {
            let _ = focus_view_guard(&mut g.0, stays);
        }
        close_views(&mut g.0, to_close.into_iter());
    });
    if let Some((path, text)) = to_write(cx) {
        let _ = tabs_file::save(&path, &text);
    }
}

/// Closes tabs that are not on screen, so no sleeping neighbor wakes up.
fn close_views(client: &mut Client, views: impl Iterator<Item = u64>) {
    let shown = client.tabs.get(client.selected).map(|t| t.view_id);
    for view in views.filter(|v| Some(*v) != shown) {
        if let Some(at) = client
            .index_of(view)
            .filter(|_| !client.asks_to_close(view))
        {
            client.close_confirmed(at);
        }
    }
}

/// Before tabs of this window close: shows the tab that stays, the next one or else the one
/// before, or a new chat when none stays.
pub(crate) fn step_off(ws: &Ws, closing: &[String], cx: &mut Context<Ws>) {
    let tabs = ws.shell.visual_tabs();
    let goes = |id: &str| closing.iter().any(|c| c == id);
    let Some(at) = tabs
        .iter()
        .position(|t| t.active)
        .filter(|at| goes(&tabs[*at].id))
    else {
        return;
    };
    let next = tabs[at..].iter().chain(tabs[..at].iter().rev());
    let next = next.copied().find(|t| !goes(&t.id));
    let view = next.and_then(|t| ws.live.tab_view_ids.get(&t.id).copied());
    let shown = cx.update_global::<Pcg, _>(|g, _| {
        match view.and_then(|v| g.0.index_of(v)) {
            Some(at) => g.0.select(at),
            None => g.0.new_tab(),
        }
        g.0.tabs.get(g.0.selected).map(|t| t.view_id)
    });
    if let Some(view) = shown {
        let own = cx.entity_id();
        let state = global(cx);
        let at = state.at(own);
        if !state.holds(at, view) {
            claim(view, cx);
        }
    }
}

/// Does what a dragged tab was let go for.
pub(crate) fn drop_tabs(
    ws: &mut Ws,
    ids: &[String],
    to: TabDrop,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    let view = |id: &String| ws.live.tab_view_ids.get(id).copied();
    let views: Vec<u64> = ids.iter().filter_map(view).collect();
    let live = ws.is_live_mode() && cx.has_global::<Pcg>();
    match to {
        TabDrop::Here { before } if live => {
            let before = before.as_ref().and_then(view);
            cx.update_global::<Pcg, _>(|g, _| g.0.reorder_tabs(&views, before));
            ws.live.last_projection_key = None;
            ws.sync_live_after(window, cx);
        }
        TabDrop::Here { before } => ws.shell.reorder_tabs(ids, before.as_deref()),
        TabDrop::Chat => {
            let Some(tab) = ids
                .first()
                .and_then(|id| ws.shell.tabs.iter().find(|t| t.id == *id))
            else {
                return;
            };
            let title = tab.title.clone();
            let (chat, agent) = crate::tab_menu_glue::chat_of(ws, &tab.id, cx);
            crate::chat_drop::link(ws, &chat, &agent, &title, window, cx);
        }
        TabDrop::Window { window: to, before } if live => {
            move_to_window(ws, &views, to, before, window, cx);
        }
        TabDrop::Outside(at) if live => {
            let at = at.map(|(x, y)| gpui::point(px(x), px(y)));
            move_to_new_window(ws, &views, at, window, cx);
        }
        // Example chats live in one window.
        TabDrop::Window { .. } | TabDrop::Outside(_) => {}
    }
}

/// Moves tabs to the window `to`, before its tab `before`, and shows the first of them there.
fn move_to_window(
    ws: &mut Ws,
    views: &[u64],
    to: WindowId,
    before: Option<String>,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    let Some(target) = handles(cx).into_iter().find(|h| h.window_id() == to) else {
        return;
    };
    let found = target.read_with(cx, |other, _| {
        before.and_then(|id| other.live.tab_view_ids.get(&id).copied())
    });
    let (Ok(before), Ok(owner)) = (found, target.entity(cx)) else {
        return;
    };
    let (moved, pins) = leave(ws, views, cx);
    let state = global(cx);
    for view in &moved {
        state.give(*view, owner.entity_id());
    }
    cx.update_global::<Pcg, _>(|g, _| g.0.reorder_tabs(&moved, before));
    after_leaving(ws, window, cx);
    cx.defer(move |cx| {
        let _ = target.update(cx, |ws, window, cx| {
            ws.shell.pinned_tab_ids.extend(pins);
            show_moved(ws, moved.first().copied(), window, cx);
            window.activate_window();
        });
    });
}

pub(crate) fn show_moved(
    ws: &mut Ws,
    view: Option<u64>,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    ws.flush_live_draft_now(cx);
    let prev = cx.update_global::<Pcg, _>(|g, _| {
        let prev = g.0.tabs.get(g.0.selected).map(|t| t.view_id);
        if let Some(at) = view.and_then(|v| g.0.index_of(v)) {
            g.0.select(at);
        }
        prev
    });
    show_apart(ws, prev, window, cx);
}

/// Opens a new window with `views`, which leave this one.
fn move_to_new_window(
    ws: &mut Ws,
    views: &[u64],
    at: Option<gpui::Point<gpui::Pixels>>,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    let (moved, pins) = leave(ws, views, cx);
    if moved.is_empty() {
        return;
    }
    after_leaving(ws, window, cx);
    cx.defer(move |cx| agent_window::open_moved(moved, pins, at, cx));
}

/// First content of a window that tabs were moved into.
pub(crate) fn settle_in(
    ws: &mut Ws,
    views: &[u64],
    pins: Vec<String>,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    for view in views {
        claim(*view, cx);
    }
    ws.shell.pinned_tab_ids.extend(pins);
    show_moved(ws, views.first().copied(), window, cx);
}

/// Takes `views` out of this window. Returns those still open, in order, and the pinned ids.
fn leave(ws: &mut Ws, views: &[u64], cx: &mut Context<Ws>) -> (Vec<u64>, Vec<String>) {
    ws.flush_live_draft_now(cx);
    let ids: Vec<String> = ws
        .shell
        .visual_tabs()
        .into_iter()
        .filter(|t| {
            ws.live
                .tab_view_ids
                .get(&t.id)
                .is_some_and(|v| views.contains(v))
        })
        .map(|t| t.id.clone())
        .collect();
    let moved = ids
        .iter()
        .filter_map(|id| ws.live.tab_view_ids.get(id).copied())
        .collect();
    step_off(ws, &ids, cx);
    let pins = ids
        .into_iter()
        .filter(|id| ws.shell.pinned_tab_ids.remove(id))
        .collect();
    (moved, pins)
}

/// Draws the strip without the moved tabs. A second window left with nothing but a new chat
/// closes.
fn after_leaving(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    ws.sync_live_after(window, cx);
    let own = cx.entity_id();
    let second = global(cx).at(own) > 0;
    let empty = ws.shell.tabs.iter().all(|t| !t.has_session) && !cx.global::<Pcg>().0.has_draft();
    if second && empty && ws.shell.active_nav.is_native() {
        window.defer(cx, crate::window_bounds::close_window);
    }
}

#[cfg(test)]
pub(crate) fn saved_now(cx: &mut App) -> Gateways {
    let _ = to_write(cx);
    global(cx).file().clone()
}

#[cfg(test)]
#[path = "window_tabs_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "window_return_tests.rs"]
mod window_return;
