//! Terminal tool: interactive shells on the machine that owns the chat.
//!
//! Terminals belong to the window, not to a chat: switching chats keeps them running and brings
//! forward one already in the new chat's folder. Closing a terminal, the window, or the app ends
//! its shell; hiding the tool does not. After a relaunch the tabs come back with their recent text
//! and a new shell each.

pub(crate) mod agent;
mod boxes;
mod drop;
mod face;
mod history;
mod ime;
mod keys;
#[cfg(windows)]
mod local;
mod machines;
mod paint;
mod pane;
mod read;
mod screen;
mod session;
mod store;
mod text;
pub(super) mod view;
mod vt;
mod width;

use std::collections::HashMap;
use std::time::Duration;

use gpui::{
    App, AppContext, Entity, Focusable, Global, Pixels, Point, Subscription, Task, WeakEntity,
    Window, WindowId,
};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings as s;
use wings_protocol::core::chat::agent_output::Position;

use self::pane::{Pane, PaneEvent};
pub(super) use self::read::read;
use self::session::{Launch, Shells};
use super::{Cx, Tool, Ws, state, warn};
use crate::live_rest_ext::RestTarget;
use crate::workspace_actions::browser_pane;

/// How long quitting waits for shells to be ended.
const QUIT_WAIT: Duration = Duration::from_millis(1_500);

/// Longest name a tab can be given.
const MAX_NAME: usize = 80;
/// How long changes are collected before the terminals are remembered again.
const REMEMBER_DELAY: Duration = Duration::from_millis(750);

/// What a tab shows.
enum Source {
    /// A shell, and the saved connection it runs on, to tell machines apart.
    Shell(String),
    /// Output of one of the agent's processes, read up to `seen`.
    Agent { process: String, seen: Position },
}

struct Tab {
    id: u64,
    pane: Entity<Pane>,
    source: Source,
    /// The chat it was opened in, or whose process it shows, with its agent and machine. Only
    /// that chat's agent may read it.
    chat: String,
    profile: String,
    machine: String,
    /// The name the user gave it.
    name: Option<String>,
    /// Grows each time the tab comes forward.
    used: u64,
    _events: Subscription,
}

impl Tab {
    fn title(&self, cx: &App) -> String {
        let own = || self.pane.read(cx).title.clone();
        self.name.clone().unwrap_or_else(own)
    }
    /// The connection its shell runs on.
    fn connection(&self) -> Option<&str> {
        match &self.source {
            Source::Shell(connection) => Some(connection),
            Source::Agent { .. } => None,
        }
    }
}

pub(crate) fn running(ws: &Ws, cx: &App) -> Vec<String> {
    ws.browser_pane
        .tools
        .terminal
        .tabs
        .iter()
        .filter(|tab| {
            matches!(
                tab.pane.read(cx).status,
                pane::Status::Starting | pane::Status::Open | pane::Status::Reconnecting
            )
        })
        .map(|tab| tab.title(cx))
        .collect()
}

/// A tab's name being edited.
struct Renaming {
    id: u64,
    input: Entity<ComposerInput>,
    _events: Subscription,
}

enum Menu {
    /// Copy, paste, and select all, for the terminal in front.
    Screen(Point<Pixels>),
    Tab(u64, Point<Pixels>),
    /// Where to open a new terminal.
    Machines(Point<Pixels>),
}

/// Every terminal of the window.
#[derive(Default)]
pub(crate) struct TerminalState {
    tabs: Vec<Tab>,
    active: u64,
    next: u64,
    menu: Option<Menu>,
    /// The folder last matched to a terminal, so a manual choice is kept until the chat changes.
    followed: Option<(String, String)>,
    /// Whether closing the window and quitting are being watched for.
    watched: bool,
    shells: Shells,
    surfaced: agent::Surfaced,
    renaming: Option<Renaming>,
    /// Waiting to remember the terminals.
    save: Option<Task<()>>,
}

impl TerminalState {
    fn index(&self) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == self.active)
    }
    fn bring_forward(&mut self, id: u64) {
        self.active = id;
        let latest = self.tabs.iter().map(|t| t.used).max().unwrap_or(0);
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.used = latest + 1;
        }
    }
    fn front(&self) -> Option<&Entity<Pane>> {
        self.index().map(|i| &self.tabs[i].pane)
    }
    pub(super) fn has_menu(&self) -> bool {
        self.menu.is_some()
    }
    pub(super) fn dismiss_menus(&mut self) -> bool {
        self.menu.take().is_some()
    }
    #[cfg(test)]
    pub(super) fn open_screen_menu_for_test(&mut self, position: Point<Pixels>) {
        self.menu = Some(Menu::Screen(position));
    }
}

/// Prepares the tool for a frame: opens a first terminal and follows the chat's folder.
pub(super) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let theme = crate::secondary_fallback::resolve_theme_with_skin(ws.theme, &ws.skin);
    for tab in &state(ws).terminal.tabs {
        tab.pane.update(cx, |pane, cx| pane.set_theme(theme, cx));
    }
    follow_folder(ws, cx);
    restore(ws, window, cx);
    agent::sync(ws, window, cx);
    let terminal = &mut state(ws).terminal;
    if terminal.tabs.is_empty() {
        create(ws, window, cx);
    } else if terminal.index().is_none() {
        let first = terminal.tabs[0].id;
        terminal.bring_forward(first);
    }
}

fn follow_folder(ws: &mut Ws, cx: &Cx<'_>) {
    let connection = ws.workspace.connection_id.clone();
    let Some(cwd) = ws.browser_pane.tools.scope().and_then(|c| c.cwd.clone()) else {
        return;
    };
    let cwd = cwd.trim_end_matches(['/', '\\']).to_owned();
    let terminal = &mut state(ws).terminal;
    let now = Some((connection.clone(), cwd.clone()));
    if terminal.followed == now {
        return;
    }
    terminal.followed = now;
    let here = |t: &Tab| {
        let folder = &t.pane.read(cx).cwd;
        t.connection() == Some(connection.as_str()) && folder.trim_end_matches(['/', '\\']) == cwd
    };
    let settled = terminal.index().is_some_and(|i| here(&terminal.tabs[i]));
    if !settled && let Some(tab) = terminal.tabs.iter().find(|t| here(t)) {
        let id = tab.id;
        terminal.bring_forward(id);
    }
}

/// Where a shell for `profile` runs: the gateway in use. `None` while it is not connected.
fn launch(ws: &mut Ws, profile: &str, cwd: String) -> Option<Launch> {
    let target = RestTarget::capture(ws, Some(profile), None).ok()??;
    Some(Launch {
        connection: target.client.connection().clone(),
        profile: target.profile.clone().unwrap_or_default(),
        cwd,
        shells: state(ws).terminal.shells.clone(),
    })
}

/// Opens a new terminal in the chat's folder and brings it forward.
pub(super) fn create(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    // A cached project may have a chat with the same id on another agent.
    // Its folder and profile must never choose where a new shell runs.
    let profile = crate::workspace_mutations::norm_profile(&ws.workspace.active_profile).to_owned();
    let scope = ws.browser_pane.tools.scope();
    let cwd = match scope {
        Some(s) if s.profile == profile => s.cwd.clone(),
        _ => ws.shell.status_bar.cwd.clone(),
    };
    let chat = scope.map(|c| c.chat.clone()).unwrap_or_default();
    let Some(launch) = launch(ws, &profile, cwd.unwrap_or_default()) else {
        return false;
    };
    if ws.live.last_timeline_rev.is_some()
        && let Some(view) = crate::workspace::draft_store::displayed_view_id(ws)
    {
        let Some(global) = cx.try_global::<crate::globals::ProtocolClientGlobal>() else {
            return false;
        };
        let client = &global.0;
        let Some(tab) = crate::live_client::helpers::displayed_tab(client, Some(view)) else {
            return false;
        };
        if crate::workspace_mutations::norm_profile(&tab.profile) != profile
            || client.gateway_url_for(tab) != Some(launch.connection.url.as_str())
        {
            return false;
        }
    }
    let source = Source::Shell(ws.workspace.connection_id.clone());
    let chat = (chat, profile);
    let shell = Some((launch, String::new()));
    let id = add_tab(ws, source, chat, None, shell, window, cx);
    select(ws, id, window, cx);
    remember(ws, window, cx);
    true
}

/// Adds a tab beside the one in front. `shell` says where its shell runs and what to show above
/// it; a tab without one only shows output.
fn add_tab(
    ws: &mut Ws,
    source: Source,
    (chat, profile): (String, String),
    name: Option<String>,
    shell: Option<(Launch, String)>,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> u64 {
    let machine = ws.workspace.connection_id.clone();
    let theme = crate::secondary_fallback::resolve_theme_with_skin(ws.theme, &ws.skin);
    let (launch, text) = shell.unzip();
    let pane = cx.new(|cx| Pane::new(launch, text.unwrap_or_default(), theme, window, cx));
    let terminal = &mut state(ws).terminal;
    terminal.next += 1;
    let id = terminal.next;
    let events = cx.subscribe_in(&pane, window, move |ws, _, event, window, cx| {
        on_event(ws, id, event, window, cx);
    });
    if !std::mem::replace(&mut terminal.watched, true) {
        end_with_window(cx.weak_entity(), terminal.shells.clone(), window, cx);
    }
    // The agent's tabs line up at the end, away from where the user is working.
    let beside = terminal
        .index()
        .filter(|_| matches!(source, Source::Shell(_)));
    let at = beside.map_or(terminal.tabs.len(), |i| i + 1);
    let tab = Tab {
        id,
        pane,
        source,
        chat,
        profile,
        machine,
        name,
        used: 0,
        _events: events,
    };
    terminal.tabs.insert(at, tab);
    cx.notify();
    id
}

/// Whether this window's terminals are remembered between runs.
fn is_remembered(ws: &Ws) -> bool {
    ws.options.state_preset.is_none()
}

/// Brings back the terminals remembered for the gateway in use.
fn restore(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if !is_remembered(ws) {
        return;
    }
    let connection = ws.workspace.connection_id.clone();
    if !store::is_waiting(cx) {
        return;
    }
    let Some(here) = launch(ws, "", String::new()) else {
        return;
    };
    let saved = store::take(&connection, &here.connection.url, cx);
    if saved.is_empty() {
        return;
    }
    let fresh = state(ws).terminal.tabs.is_empty();
    for tab in saved {
        let Some(launch) = launch(ws, &tab.profile, tab.cwd) else {
            continue;
        };
        let chat = (tab.chat, tab.profile);
        let source = Source::Shell(connection.clone());
        let shell = Some((launch, tab.history));
        let id = add_tab(ws, source, chat, tab.name, shell, window, cx);
        let terminal = &mut state(ws).terminal;
        // Added one after another, so each goes behind the last.
        if let Some(at) = terminal.tabs.iter().position(|t| t.id == id) {
            let added = terminal.tabs.remove(at);
            if !tab.shell.is_empty() {
                added.pane.update(cx, |pane, _| pane.title = tab.shell);
            }
            terminal.tabs.push(added);
        }
        if fresh && tab.front {
            terminal.bring_forward(id);
        }
    }
    remember(ws, window, cx);
}

/// Hands the terminals as they are now to the store.
fn remember(ws: &mut Ws, window: &Window, cx: &mut Cx<'_>) {
    remember_as(ws, window.window_handle().window_id().as_u64(), cx);
}

fn remember_as(ws: &mut Ws, window: u64, cx: &mut Cx<'_>) {
    if !is_remembered(ws) {
        return;
    }
    let terminal = &state(ws).terminal;
    let mut saved = Vec::new();
    for tab in &terminal.tabs {
        let Source::Shell(connection) = &tab.source else {
            continue;
        };
        let history = tab.pane.update(cx, |pane, _| pane.history().to_owned());
        let pane = tab.pane.read(cx);
        let Some(launch) = &pane.launch else { continue };
        saved.push(store::Saved {
            connection: connection.clone(),
            url: launch.connection.url.clone(),
            profile: launch.profile.clone(),
            cwd: pane.cwd.clone(),
            chat: tab.chat.clone(),
            name: tab.name.clone(),
            shell: pane.title.clone(),
            history,
            front: tab.id == terminal.active,
        });
    }
    store::put(window, saved, cx);
}

/// Remembers the terminals soon, once for everything that happens until then.
fn remember_soon(ws: &mut Ws, window: &Window, cx: &mut Cx<'_>) {
    if state(ws).terminal.save.is_some() || !is_remembered(ws) {
        return;
    }
    let id = window.window_handle().window_id().as_u64();
    let save = cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(REMEMBER_DELAY).await;
        let _ = weak.update(cx, |ws, cx| {
            state(ws).terminal.save = None;
            remember_as(ws, id, cx);
        });
    });
    state(ws).terminal.save = Some(save);
}

/// Follows a chat whose first message gave it its lasting name.
pub(super) fn chat_was_saved(ws: &mut Ws, was: &str, now: &str) {
    let tabs = &mut state(ws).terminal.tabs;
    for tab in tabs.iter_mut().filter(|t| t.chat == was) {
        now.clone_into(&mut tab.chat);
    }
}

#[derive(Default)]
struct TerminalLifecycle {
    windows: HashMap<WindowId, (WeakEntity<Ws>, Shells)>,
}

impl Global for TerminalLifecycle {}

/// Ends the window's shells when it closes or the app quits, after remembering its terminals.
/// Shares one `on_window_closed` and one `on_app_quit` subscription across the whole app so
/// closing a window drops its `WeakEntity<Ws>` and `Shells` handle immediately.
fn end_with_window(ws: WeakEntity<Ws>, shells: Shells, window: &Window, cx: &mut App) {
    if !cx.has_global::<TerminalLifecycle>() {
        cx.set_global(TerminalLifecycle::default());
        cx.on_window_closed(|cx, closed| {
            let entry = cx
                .has_global::<TerminalLifecycle>()
                .then(|| cx.global_mut::<TerminalLifecycle>().windows.remove(&closed))
                .flatten();
            if let Some((_, shells)) = entry {
                store::close(closed.as_u64(), cx.windows().is_empty(), cx);
                shells.end_all();
            }
        })
        .detach();
        cx.on_app_quit(|cx| {
            let entries: Vec<_> = if cx.has_global::<TerminalLifecycle>() {
                std::mem::take(&mut cx.global_mut::<TerminalLifecycle>().windows)
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            };
            // The final window may already have closed. Its last shell close can still
            // be waiting for the debounced store write and the remote hangup.
            for (own, (ws, _)) in &entries {
                let _ = ws.update(cx, |ws, cx| remember_as(ws, own.as_u64(), cx));
            }
            store::flush(cx);
            for (_, (_, shells)) in entries {
                shells.end_all();
            }
            session::wait_for_ended(QUIT_WAIT);
            async {}
        })
        .detach();
    }
    cx.global_mut::<TerminalLifecycle>()
        .windows
        .insert(window.window_handle().window_id(), (ws, shells));
}

fn on_event(ws: &mut Ws, id: u64, event: &PaneEvent, window: &mut Window, cx: &mut Cx<'_>) {
    match event {
        PaneEvent::Exited => close(ws, id, window, cx),
        PaneEvent::OpenLink { url, external } => {
            if *external {
                browser_pane::open_external(ws, url, cx);
            } else {
                let _ = browser_pane::open_link_default(ws, url, Some(window), false, cx);
            }
        }
        PaneEvent::AddToChat(text) => {
            ws.insert_reference(&fenced(text), window, cx);
        }
        PaneEvent::Menu(at) => {
            state(ws).terminal.menu = Some(Menu::Screen(*at));
            cx.notify();
        }
        PaneEvent::Changed => remember_soon(ws, window, cx),
    }
}

/// The selection as a code block, with a fence longer than any inside it.
fn fenced(text: &str) -> String {
    let longest = text
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{}\n{fence}", text.trim_matches('\n'))
}

pub(super) fn select(ws: &mut Ws, id: u64, window: &mut Window, cx: &mut Cx<'_>) {
    let terminal = &mut state(ws).terminal;
    terminal.bring_forward(id);
    if let Some(focus) = terminal.front().map(|p| p.read(cx).focus.clone()) {
        window.focus(&focus, cx);
    }
    remember_soon(ws, window, cx);
    cx.notify();
}

/// Ends a terminal; the next one comes forward, and the tool closes after the last.
pub(super) fn close(ws: &mut Ws, id: u64, window: &mut Window, cx: &mut Cx<'_>) {
    let terminal = &mut state(ws).terminal;
    let Some(at) = terminal.tabs.iter().position(|t| t.id == id) else {
        return;
    };
    // A shell can exit while the user types in another field. Do not even
    // briefly focus the next shell: blur handlers may commit edits.
    let owned_focus = terminal.tabs[at].pane.read(cx).focus.is_focused(window);
    terminal.tabs.remove(at);
    if terminal.active == id {
        let next = terminal.tabs.get(at).or_else(|| terminal.tabs.last());
        let next = next.map_or(0, |t| t.id);
        terminal.bring_forward(next);
    }
    if terminal.renaming.as_ref().is_some_and(|r| r.id == id) {
        terminal.renaming = None;
    }
    remember(ws, window, cx);
    let terminal = &state(ws).terminal;
    if terminal.tabs.is_empty() {
        return super::close_tab(ws, Tool::Terminal, owned_focus, window, cx);
    }
    if owned_focus && state(ws).front() == Some(Tool::Terminal) {
        focus_front(ws, window, cx);
    }
    cx.notify();
}

fn close_others(ws: &mut Ws, id: u64, window: &mut Window, cx: &mut Cx<'_>) {
    state(ws).terminal.tabs.retain(|t| t.id == id);
    select(ws, id, window, cx);
    remember(ws, window, cx);
}

fn close_all(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    state(ws).terminal.tabs.clear();
    remember(ws, window, cx);
    super::close(ws, Tool::Terminal, window, cx);
}

/// Closes the shell in front.
pub(super) fn close_active(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let id = state(ws).terminal.active;
    close(ws, id, window, cx);
}

/// Whether the terminal in front has the keyboard.
pub(crate) fn has_focus(ws: &Ws, window: &Window, cx: &gpui::App) -> bool {
    let front = ws.browser_pane.tools.terminal.front();
    front.is_some_and(|pane| pane.read(cx).focus.is_focused(window))
}

/// Whether the terminal in front has received its open metadata and accepts input.
#[cfg(test)]
pub(super) fn is_open(ws: &Ws, cx: &gpui::App) -> bool {
    let front = ws.browser_pane.tools.terminal.front();
    front.is_some_and(|pane| pane.read(cx).status == pane::Status::Open)
}

/// Starts editing a tab's name in its place.
fn begin_rename(ws: &mut Ws, id: u64, window: &mut Window, cx: &mut Cx<'_>) {
    let mut tabs = state(ws).terminal.tabs.iter();
    let Some(name) = tabs.find(|t| t.id == id).map(|t| t.title(cx)) else {
        return;
    };
    let input = cx.new(|cx| {
        let mut input = ComposerInput::new(s::FILE_MENU_RENAME_LABEL, true, cx);
        input.set_text(name, cx);
        input.select_all();
        input
    });
    let events = cx.subscribe_in(&input, window, |ws, input, event, window, cx| match event {
        ComposerInputEvent::Submit(text) => finish_rename(ws, Some(text.clone()), window, cx),
        ComposerInputEvent::Escape => finish_rename(ws, None, window, cx),
        ComposerInputEvent::FocusChanged(false) => {
            let text = input.read(cx).text().to_owned();
            finish_rename(ws, Some(text), window, cx);
        }
        _ => {}
    });
    window.focus(&input.focus_handle(cx), cx);
    state(ws).terminal.renaming = Some(Renaming {
        id,
        input,
        _events: events,
    });
    cx.notify();
}

fn finish_rename(ws: &mut Ws, name: Option<String>, window: &mut Window, cx: &mut Cx<'_>) {
    let Some(renaming) = state(ws).terminal.renaming.take() else {
        return;
    };
    let name = name.map(|n| n.split_whitespace().collect::<Vec<_>>().join(" "));
    let name = name.map(|n| n.chars().take(MAX_NAME).collect::<String>());
    let mut tabs = state(ws).terminal.tabs.iter_mut();
    // An empty or unchanged name keeps the tab as it was, still following its shell.
    if let Some(tab) = tabs.find(|t| t.id == renaming.id)
        && let Some(name) = name.filter(|n| !n.is_empty() && *n != tab.title(cx))
    {
        tab.name = Some(name);
    }
    if renaming.input.focus_handle(cx).is_focused(window) {
        focus_front(ws, window, cx);
    }
    remember(ws, window, cx);
    cx.notify();
}

/// Handle of the terminal in front, for the panel to focus.
pub(super) fn focus_front(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let front = state(ws).terminal.front();
    if let Some(focus) = front.map(|p| p.read(cx).focus.clone()) {
        window.focus(&focus, cx);
    }
}

/// A terminal shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Toggle,
    New,
    Next,
    Previous,
    Close,
}

pub(crate) fn run(ws: &mut Ws, command: Command, window: &mut Window, cx: &mut Cx<'_>) {
    let shown = state(ws).front() == Some(Tool::Terminal);
    match command {
        // Hiding keeps every shell running.
        Command::Toggle if shown => super::close(ws, Tool::Terminal, window, cx),
        Command::Toggle => super::open(ws, Tool::Terminal, window, cx),
        Command::New => {
            let first = state(ws).terminal.tabs.is_empty();
            if !shown {
                super::open(ws, Tool::Terminal, window, cx);
            }
            // Opening the tool may have started or brought back a shell already.
            let mut tabs = state(ws).terminal.tabs.iter();
            let done = first && tabs.any(|t| t.connection().is_some());
            if !done && !create(ws, window, cx) {
                warn(ws, super::view::OFFLINE, None, cx);
            }
        }
        Command::Next | Command::Previous => {
            let terminal = &state(ws).terminal;
            let (count, at) = (terminal.tabs.len(), terminal.index().unwrap_or(0));
            if shown && count > 1 {
                let step = if command == Command::Next {
                    1
                } else {
                    count - 1
                };
                let id = terminal.tabs[(at + step) % count].id;
                select(ws, id, window, cx);
            }
        }
        Command::Close if shown => {
            let id = state(ws).terminal.active;
            close(ws, id, window, cx);
        }
        Command::Close => {}
    }
}

#[cfg(test)]
pub(crate) fn open_fake_live_tab_for_test(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let id = add_tab(
        ws,
        Source::Shell("fixture".into()),
        ("s1".into(), "default".into()),
        None,
        None,
        window,
        cx,
    );
    let term = &mut state(ws).terminal;
    term.bring_forward(id);
    if let Some(pane) = term.front().cloned() {
        pane.update(cx, |p, _| p.status = pane::Status::Open);
    }
    super::open(ws, Tool::Terminal, window, cx);
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::workspace::ConnectionMode;

    #[gpui::test]
    fn closing_window_releases_terminal_lifecycle_shells(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let opts = crate::RuntimeOptions::default();
        cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
        let mut retained = Vec::new();
        for _ in 0..10 {
            let shells = Shells::default();
            let win = cx.add_window(|_, cx| {
                Ws::from_loaded(
                    LoadedWorkspace::empty(None),
                    ConnectionMode::Connected,
                    opts.clone(),
                    cx,
                )
            });
            let _ = win.update(cx, |_, w, cx| {
                end_with_window(cx.weak_entity(), shells.clone(), w, cx);
                w.remove_window();
            });
            cx.run_until_parked();
            retained.push(shells);
        }
        let leaked: usize = retained.iter().filter(|s| s.ref_count() > 1).count();
        assert_eq!(
            leaked, 0,
            "closed windows must release Shells held by lifecycle hooks"
        );
    }
}
