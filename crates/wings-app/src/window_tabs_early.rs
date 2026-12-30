//! The chat used last is opened before the gateway answers, in the main window. When the saved tabs
//! come back it takes its old place there, or goes to the window that had it.
use super::*;

/// Opens saved tabs behind the open ones, and shows the front one when `show` is set, the user
/// has not started anything and wants the last chat back. Returns the ids to pin.
pub(super) fn restore(
    saved: &SavedWindow,
    early: Option<&str>,
    show: bool,
    cx: &mut App,
) -> Vec<String> {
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

fn tab_of(view: u64, client: &Client) -> Option<&wings_protocol::core::Tab> {
    client.tabs.iter().find(|t| t.view_id == view)
}

/// Where `view` was among the tabs of `saved`.
pub(super) fn place_of(view: u64, saved: &SavedWindow, client: &Client) -> Option<(usize, u64)> {
    let tab = tab_of(view, client).filter(|t| !t.chat.stored.is_empty())?;
    let same = |s: &SavedTab| s.agent == tab.profile && tab.owns_session(&s.chat);
    Some((saved.tabs.iter().position(same)?, view))
}

/// The only open chat, when one of `others` had it and the main window did not.
pub(super) fn find_stray(
    main: Option<&SavedWindow>,
    others: &[SavedWindow],
    cx: &App,
) -> Option<u64> {
    let client = &cx.global::<Pcg>().0;
    let [only] = &client.tabs[..] else {
        return None;
    };
    let had = |w: &SavedWindow| place_of(only.view_id, w, client).is_some();
    (!main.is_some_and(had) && others.iter().any(had)).then_some(only.view_id)
}

/// Keeps `stray` for its own window and shows the main window's own front tab instead, or a new
/// chat when it had none.
pub(super) fn set_aside(stray: Option<u64>, main: &SavedWindow, cx: &mut App) {
    // The gateway may not want the last chat back; it is closed by now.
    let open = |view: &u64| tab_of(*view, &cx.global::<Pcg>().0).is_some();
    let stray = stray.filter(open);
    global(cx).early = stray;
    let Some(stray) = stray else { return };
    cx.update_global::<Pcg, _>(|g, _| {
        let client = &mut g.0;
        let mut own: Vec<(usize, u64)> = client
            .tabs
            .iter()
            .map(|t| t.view_id)
            .collect::<Vec<_>>()
            .into_iter()
            .filter(|view| *view != stray)
            .filter_map(|view| place_of(view, main, client))
            .collect();
        own.sort_unstable();
        let front = own.iter().find(|(at, _)| Some(*at) == main.front);
        match front.or(own.first()).and_then(|(_, v)| client.index_of(*v)) {
            Some(at) if client.resume_last_session == Some(true) => client.select(at),
            _ => client.new_tab(),
        }
    });
}

/// Leaves out a window whose chats all come back in an earlier one: it would open empty. Older
/// versions saved a closed window like that.
pub(super) fn drop_copies(main: Option<&SavedWindow>, others: &mut Vec<SavedWindow>) {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut brings_a_chat = |w: &SavedWindow| {
        let mut new = false;
        for tab in &w.tabs {
            new |= tab.chat.is_empty() || seen.insert((tab.agent.clone(), tab.chat.clone()));
        }
        new
    };
    if let Some(main) = main {
        brings_a_chat(main);
    }
    others.retain(brings_a_chat);
}

/// The main window opens where the window used last was. When that was one of `others`, the two
/// would cover each other exactly: that one takes the place where the main window was `before`.
pub(super) fn keep_apart(
    now: Option<SavedWindowBounds>,
    before: Option<SavedWindowBounds>,
    others: &mut [SavedWindow],
) {
    if before == now || before.is_none() {
        return;
    }
    if let Some(covered) = others.iter_mut().find(|w| w.bounds == now) {
        covered.bounds = before;
    }
}

/// The pins left behind by the last window, for one opened from the Dock.
pub(super) struct Restored {
    pub(super) pins: Vec<u64>,
}

impl Restored {
    pub(super) fn apply(self, ws: &mut Ws, cx: &App) {
        let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
            return;
        };
        let pins = self
            .pins
            .into_iter()
            .filter_map(|view| tab_of(view, client).map(crate::live_project::tab_stable_key));
        ws.shell.pinned_tab_ids.extend(pins);
    }
}

/// The last window closes. Its tabs are for the next start, or for the window
/// the Dock opens next, so they are written before the list of windows empties.
pub(super) fn last_closing(root: &gpui::Entity<Ws>, window: &mut Window, cx: &mut App) {
    let own = root.entity_id();
    if current(cx) {
        let left = root.update(cx, |ws, cx| {
            note(ws, own, window, cx);
            let views = &ws.live.tab_view_ids;
            let pins = ws.shell.pinned_tab_ids.iter();
            Restored {
                pins: pins.filter_map(|id| views.get(id).copied()).collect(),
            }
        });
        if let Some((path, text)) = to_write(cx) {
            let _ = tabs_file::save(&path, &text);
        }
        global(cx).left = Some(left);
    }
    let state = global(cx);
    state.windows.clear();
    state.closed.insert(own);
    state.save_seq += 1;
}

/// Gives a window opened after the last one closed that one's arrangement.
pub(super) fn take_over(window: &mut Window, cx: &mut Context<Ws>) -> bool {
    let Some(left) = global(cx).left.take() else {
        return false;
    };
    cx.defer_in(window, |ws, window, cx| {
        left.apply(ws, cx);
        ws.sync_live_after(window, cx);
    });
    true
}

/// The file to write, when it differs from what was written last.
pub(super) fn to_write(cx: &mut App) -> Option<(PathBuf, String)> {
    let state = global(cx);
    let url = state.gateway.clone()?;
    // Without a window the file already holds what the last one had.
    if state.windows.is_empty() {
        return None;
    }
    let windows: Vec<SavedWindow> = state.windows.iter().map(|e| e.saved.clone()).collect();
    state.file().insert(url, windows);
    let text = tabs_file::serialize(state.file());
    if text == state.written {
        return None;
    }
    state.written.clone_from(&text);
    Some((state.path.clone()?, text))
}
