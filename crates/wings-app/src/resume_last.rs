//! "Resume last session": the first window reopens the chat its agent had open last.
//!
//! Follows Desktop's `use-remembered-navigation.ts`. It waits for the chat list and for the
//! gateway's `display.resume_last_session`, both of which Wings reads anyway, and gives up as soon
//! as the user opened or typed something.
//!
//! When the gateway wanted it the last time, the chat is opened while the connection is still
//! being made, and closed again if the gateway then says otherwise.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::{App, BorrowAppContext, Context, EntityId, Global, Window, WindowId};
use wings_protocol::core::{Client, Phase};
use wings_shell::model::ShellAction;
use wings_sidebar::model::SidebarAction;

use crate::globals::ProtocolClientGlobal;
use crate::live_client::helpers::{focus_view_guard, restore_view_guard};
use crate::prefs::last_chat;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

type Ws = WingsWorkspace;

/// A chat opened automatically by [`on_sync`] while launch restore is still pending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AutoOpened {
    pub(crate) agent: String,
    pub(crate) chat: String,
    pub(crate) view: Option<u64>,
}

#[derive(Default)]
struct LastChats {
    /// The window that may restore: the first one that came online.
    launch: Option<EntityId>,
    /// The workspace window the user used last; only it updates `last_chats`.
    active: Option<WindowId>,
    observed: HashSet<WindowId>,
    settled: bool,
    /// Opened before the gateway answered; `None` inside when nothing was to be opened.
    early: Option<Option<String>>,
    /// Kept past `settled` so a late roster still distinguishes an automatic open from user work.
    auto_opened: Option<AutoOpened>,
    /// Flipped once the person selects a chat, tab, nav target or presses a non-modifier key.
    user_acted: bool,
    saved: HashMap<String, String>,
    wanted: HashMap<String, bool>,
    /// The last chat is about to be opened.
    opening: bool,
}

impl Global for LastChats {}

#[derive(Debug, PartialEq, Eq)]
enum Restore {
    /// The chat list or the setting has not arrived.
    Wait,
    Open(String),
    /// The user already moved on, turned it off, or there is nothing to open.
    Skip,
}

fn agent_key(client: &Client) -> Option<String> {
    Some(format!("{} {}", client.gateway_url()?, client.profile()))
}

fn restore(client: &Client, remembered: impl FnOnce() -> Option<String>) -> Restore {
    let untouched = client.tabs.len() == 1
        && client.chat.id.is_empty()
        && client.chat.stored.is_empty()
        && !client.has_draft()
        && client.bot_pending().is_none();
    if !untouched || client.resume_last_session == Some(false) {
        return Restore::Skip;
    }
    if !client.list_settled || client.resume_last_session.is_none() {
        return Restore::Wait;
    }
    let listed = |id: &String| client.sessions.iter().any(|session| session.id == *id);
    remembered()
        .filter(listed)
        .map_or(Restore::Skip, Restore::Open)
}

/// Whether the choice between the last chat and a new one was made.
pub(crate) fn is_settled(cx: &App) -> bool {
    cx.try_global::<LastChats>()
        .is_some_and(|last| last.settled && !last.opening)
}

/// What became of the chat opened early.
#[derive(Debug, PartialEq, Eq)]
enum Early {
    /// The gateway has not said enough.
    Wait,
    Keep,
    Close,
}

fn judge(client: &Client, opened: &str) -> Early {
    let used = client.has_draft() || client.chat.busy;
    if client.tabs.len() != 1 || client.chat.stored != opened || used {
        return Early::Keep;
    }
    if client.resume_last_session == Some(false) {
        return Early::Close;
    }
    let known = client.list_settled && client.resume_last_session.is_some();
    if !known || client.phase != Phase::Online || client.opening() {
        return Early::Wait;
    }
    let listed = client.sessions.iter().any(|session| session.id == opened);
    if client.retry && !listed {
        Early::Close
    } else {
        Early::Keep
    }
}

fn is_blank(client: &Client) -> bool {
    client.tabs.len() == 1
        && client.chat.id.is_empty()
        && client.chat.stored.is_empty()
        && !client.has_draft()
        && client.bot_pending().is_none()
}

fn open_after_sync(profile: String, id: String, window: &mut Window, cx: &mut Context<Ws>) {
    // This runs inside a sync, so the chat opens right after it.
    let last = cx.global_mut::<LastChats>();
    if last.user_acted {
        return;
    }
    last.opening = true;
    last.auto_opened = Some(AutoOpened {
        agent: profile.clone(),
        chat: id.clone(),
        view: None,
    });
    cx.defer_in(window, move |ws, window, cx| {
        let acted = {
            let last = cx.global_mut::<LastChats>();
            last.opening = false;
            last.user_acted || last.auto_opened.is_none()
        };
        if acted {
            cx.global_mut::<LastChats>().auto_opened = None;
            return;
        }
        let view = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            if !is_blank(&g.0) || g.0.profile() != profile {
                return None;
            }
            g.0.open_session_in_place(&id);
            g.0.tabs
                .get(g.0.selected)
                .filter(|t| t.profile == profile && t.owns_session(&id))
                .map(|t| t.view_id)
        });
        cx.global_mut::<LastChats>().auto_opened = view.map(|view| AutoOpened {
            agent: profile,
            chat: id,
            view: Some(view),
        });
        if view.is_some() {
            ws.sync_live_after(window, cx);
        }
    });
}

/// Keeps for the next start whether the gateway wants the last chat opened.
fn remember_wanted(agent: &str, path: Option<&Path>, cx: &mut Context<Ws>) {
    let client = &cx.global::<ProtocolClientGlobal>().0;
    let Some(wanted) = client.resume_last_session else {
        return;
    };
    let last = cx.global_mut::<LastChats>();
    if last.wanted.insert(agent.to_owned(), wanted) == Some(wanted) {
        return;
    }
    if last_chat::load_wanted(path, agent) != Some(wanted) {
        last_chat::schedule_wanted(path, agent, wanted);
    }
}

/// The chat opened before the gateway answered, while nothing was decided about it.
pub(crate) fn early_chat(cx: &App) -> Option<String> {
    let last = cx.try_global::<LastChats>().filter(|last| !last.settled)?;
    last.early.clone().flatten()
}

/// Consumes the chat opened automatically on launch if the user has not chosen something else.
pub(crate) fn take_auto_opened(cx: &mut App) -> Option<AutoOpened> {
    if !cx.has_global::<LastChats>() {
        return None;
    }
    let last = cx.global_mut::<LastChats>();
    let opened = last.auto_opened.take()?;
    (!last.user_acted).then_some(opened)
}

/// Cancels any pending automatic front-tab replacement once the person acts.
pub(crate) fn note_user_action(cx: &mut App) {
    let last = cx.default_global::<LastChats>();
    last.user_acted = true;
    last.auto_opened = None;
}

pub(crate) fn on_sidebar_action(action: &SidebarAction, cx: &mut App) {
    use SidebarAction as Sa;
    if matches!(
        action,
        Sa::SelectSession(_)
            | Sa::OpenSessionInNewTab(_)
            | Sa::SelectAgent(_)
            | Sa::SelectAgentInNewTab(_)
            | Sa::NewChat
            | Sa::NewChatForAgent(_)
            | Sa::NewChatTabForAgent(_)
            | Sa::NewAgent
            | Sa::Project(_)
    ) {
        note_user_action(cx);
    }
}

pub(crate) fn on_shell_action(action: &ShellAction, cx: &mut App) {
    use ShellAction as Sa;
    if matches!(
        action,
        Sa::SelectTab(_)
            | Sa::NewTab
            | Sa::CloseTab(_)
            | Sa::CloseOtherTabs(_)
            | Sa::CloseTabsToRight(_)
            | Sa::ReopenClosedTab
            | Sa::SelectNav(_)
    ) {
        note_user_action(cx);
    }
}

#[cfg(test)]
pub(crate) fn reset_for_test(cx: &mut App) {
    cx.set_global(LastChats::default());
}

/// Restores once after launch, then remembers the chat on screen.
pub(crate) fn on_sync(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    on_sync_at(ws, None, window, cx);
}

pub(crate) fn on_sync_at(
    ws: &mut Ws,
    path: Option<&Path>,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    if ws.options.state_preset.is_none() && ws.is_live_mode() {
        if crate::window_tabs::after_sync(ws, window, cx) {
            // The saved tabs bring the last chat with them.
            cx.default_global::<LastChats>().settled = true;
            return;
        }
        sync_at(path, window, cx);
    }
}

/// Whether there is no other window. One still being made is not in the list yet.
fn alone(cx: &App) -> bool {
    let windows = cx.windows();
    windows
        .iter()
        .filter(|w| w.downcast::<Ws>().is_some())
        .count()
        <= 1
}

fn is_live_window(cx: &App, id: WindowId) -> bool {
    cx.windows()
        .into_iter()
        .any(|w| w.downcast::<Ws>().is_some() && w.window_id() == id)
}

fn remember_current(path: Option<&Path>, cx: &mut Context<Ws>) {
    let client = &cx.global::<ProtocolClientGlobal>().0;
    let Some(agent) = agent_key(client) else {
        return;
    };
    let id = client.chat.stored.clone();
    if id.is_empty() {
        return;
    }
    let last = cx.global_mut::<LastChats>();
    if last.saved.get(&agent) != Some(&id) {
        last.saved.insert(agent.clone(), id.clone());
        let _ = last_chat::schedule(path, &agent, &id);
    }
}

fn on_activate(ws: &Ws, wid: WindowId, path: Option<&Path>, cx: &mut Context<Ws>) {
    if ws.options.state_preset.is_some()
        || (!ws.is_live_mode() && path.is_none())
        || !cx.has_global::<ProtocolClientGlobal>()
    {
        return;
    }
    cx.default_global::<LastChats>().active = Some(wid);
    let saved = if ws.is_live_mode() && ws.live.multi_window_pinned {
        let vid = ws
            .live
            .last_timeline_rev
            .map(|(v, _, _)| v)
            .or_else(|| displayed_view_id(ws));
        vid.and_then(|v| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| focus_view_guard(&mut g.0, v))
        })
        .and_then(|(_, prev)| prev)
    } else {
        None
    };
    remember_current(path, cx);
    if saved.is_some() {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| restore_view_guard(&mut g.0, saved));
    }
}

fn track_active_window(
    wid: WindowId,
    path: Option<&Path>,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    let newly_observed =
        cx.update_default_global::<LastChats, _>(|last, _| last.observed.insert(wid));
    if newly_observed {
        let live: HashSet<WindowId> = cx
            .windows()
            .into_iter()
            .filter(|w| w.downcast::<Ws>().is_some())
            .map(|w| w.window_id())
            .collect();
        cx.global_mut::<LastChats>()
            .observed
            .retain(|id| *id == wid || live.contains(id));
        let path: Option<PathBuf> = path.map(Path::to_path_buf);
        cx.observe_window_activation(window, move |ws, window, cx| {
            if window.is_window_active() {
                on_activate(ws, window.window_handle().window_id(), path.as_deref(), cx);
            }
        })
        .detach();
    }
    if window.is_window_active() {
        cx.global_mut::<LastChats>().active = Some(wid);
        return;
    }
    let active_win = cx
        .active_window()
        .filter(|w| w.downcast::<Ws>().is_some())
        .map(|w| w.window_id());
    let prev_alive = cx
        .global::<LastChats>()
        .active
        .is_some_and(|id| is_live_window(cx, id));
    if let Some(id) = active_win {
        cx.global_mut::<LastChats>().active = Some(id);
    } else if !prev_alive {
        cx.global_mut::<LastChats>().active = Some(wid);
    }
}

fn sync_at(path: Option<&Path>, window: &mut Window, cx: &mut Context<Ws>) {
    let own = cx.entity_id();
    let wid = window.window_handle().window_id();
    let (pending, first) = cx.update_default_global::<LastChats, _>(|last, _| {
        (!last.settled, *last.launch.get_or_insert(own) == own)
    });
    track_active_window(wid, path, window, cx);
    let Some(agent) = agent_key(&cx.global::<ProtocolClientGlobal>().0) else {
        return;
    };
    remember_wanted(&agent, path, cx);
    let early = cx.global::<LastChats>().early.clone();
    if pending
        && first
        && let Some(Some(opened)) = &early
    {
        match judge(&cx.global::<ProtocolClientGlobal>().0, opened) {
            Early::Wait => return,
            Early::Keep => cx.global_mut::<LastChats>().settled = true,
            Early::Close => {
                let last = cx.global_mut::<LastChats>();
                last.settled = true;
                last.auto_opened = None;
                cx.defer_in(window, |ws, window, cx| {
                    cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.drop_early_chat());
                    ws.sync_live_after(window, cx);
                });
                return;
            }
        }
    } else if pending && first {
        // With several windows open the user has moved past the launch.
        let alone = alone(cx);
        let acted = cx.global::<LastChats>().user_acted;
        let profile = cx.global::<ProtocolClientGlobal>().0.profile().to_owned();
        let saved = || last_chat::load(path, &agent).filter(|_| alone && !acted);
        let next = restore(&cx.global::<ProtocolClientGlobal>().0, saved);
        if next == Restore::Wait {
            let dialing = cx.global::<ProtocolClientGlobal>().0.phase == Phase::Connecting;
            if dialing && early.is_none() && !acted {
                let known = last_chat::load_wanted(path, &agent) != Some(false) && alone;
                let id = last_chat::load(path, &agent).filter(|_| known);
                cx.global_mut::<LastChats>().early = Some(id.clone());
                if let Some(id) = id {
                    open_after_sync(profile, id, window, cx);
                }
            }
            return;
        }
        cx.global_mut::<LastChats>().settled = true;
        if let Restore::Open(id) = next {
            cx.global_mut::<LastChats>().saved.insert(agent, id.clone());
            open_after_sync(profile, id, window, cx);
            return;
        }
    }
    if cx.global::<LastChats>().active != Some(wid) {
        return;
    }
    remember_current(path, cx);
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use serde_json::json;
    use tokio::sync::mpsc::UnboundedSender;
    use wings_protocol::api::{Command, Connection};
    use wings_protocol::core::Session;

    use super::*;
    use crate::globals::register_globals;
    use crate::prefs::{PREFS_FILE_NAME, UiPrefs, save_to};
    use crate::{RuntimeOptions, install_test_guards};

    fn client(resume: Option<bool>, settled: bool) -> Client {
        client_on(tokio::sync::mpsc::unbounded_channel().0, resume, settled)
    }

    fn client_on(tx: UnboundedSender<Command>, resume: Option<bool>, settled: bool) -> Client {
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://a".into(),
            profile: "default".into(),
            ..Default::default()
        });
        client.phase = Phase::Online;
        client.resume_last_session = resume;
        client.list_settled = settled;
        client.sessions = vec![Session {
            id: "s-1".into(),
            title: String::new(),
            detail: String::new(),
            active_at: 0.0,
            busy: false,
        }];
        client
    }

    #[test]
    fn restores_only_a_listed_chat_the_user_did_not_replace() {
        let known = || Some("s-1".to_owned());
        assert_eq!(restore(&client(None, true), known), Restore::Wait);
        assert_eq!(restore(&client(Some(true), false), known), Restore::Wait);
        assert_eq!(
            restore(&client(Some(true), true), known),
            Restore::Open("s-1".into())
        );
        assert_eq!(restore(&client(Some(false), true), known), Restore::Skip);
        assert_eq!(restore(&client(Some(false), false), known), Restore::Skip);
        assert_eq!(restore(&client(Some(true), true), || None), Restore::Skip);
        let gone = || Some("deleted".to_owned());
        assert_eq!(restore(&client(Some(true), true), gone), Restore::Skip);
        let mut typed = client(Some(true), true);
        typed.draft = "hello".into();
        assert_eq!(restore(&typed, known), Restore::Skip);
        let mut opened = client(Some(true), true);
        opened.chat.stored = "s-2".into();
        assert_eq!(restore(&opened, known), Restore::Skip);
        let mut second_tab = client(Some(true), true);
        second_tab.new_tab();
        assert_eq!(restore(&second_tab, known), Restore::Skip);
    }

    /// One launch opens the saved chat with one request, and later chats are remembered.
    #[gpui::test]
    fn launch_reopens_the_last_chat_once(cx: &mut TestAppContext) {
        install_test_guards();
        let options = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, options.clone(), None));
        let dir = std::env::temp_dir().join(format!("wings-resume-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(PREFS_FILE_NAME);
        assert!(last_chat::save(Some(&path), "http://a default", "s-1"));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let live = client_on(tx, None, true);
        cx.update(|cx| cx.set_global(ProtocolClientGlobal(live)));
        let win = cx.add_window(|w, cx| Ws::new_for_options(options, w, cx));
        while rx.try_recv().is_ok() {}
        let mut sync = |cx: &mut TestAppContext| {
            win.update(cx, |_, w, cx| sync_at(Some(&path), w, cx))
                .expect("sync");
            cx.run_until_parked();
            let mut methods = Vec::new();
            while let Ok(command) = rx.try_recv() {
                if let Command::Rpc { method, .. } = command {
                    methods.push(method);
                }
            }
            methods.iter().filter(|m| *m == "session.resume").count()
        };
        assert_eq!(sync(cx), 0, "the setting is not known yet");
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.resume_last_session = Some(true));
        assert_eq!(sync(cx), 1);
        let open = cx.read_global::<ProtocolClientGlobal, _>(|g, _| g.0.chat.stored.clone());
        assert_eq!(open, "s-1");
        assert_eq!((sync(cx), sync(cx)), (0, 0));
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.chat.stored = "s-2".into());
        assert_eq!(sync(cx), 0);
        let saved = last_chat::load(Some(&path), "http://a default");
        assert_eq!(saved.as_deref(), Some("s-2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// After the launch was handled, an empty new chat stays empty even when everything a restore
    /// needs is there again.
    #[gpui::test]
    fn resume_runs_only_once_per_launch(cx: &mut TestAppContext) {
        install_test_guards();
        let options = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, options.clone(), None));
        let dir = std::env::temp_dir().join(format!("wings-once-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(PREFS_FILE_NAME);
        assert!(last_chat::save(Some(&path), "http://a default", "s-1"));
        let win = cx.add_window(|w, cx| Ws::new_for_options(options, w, cx));
        // The first is the launch; the others are a New chat and a reconnect later on.
        for want in ["s-1", "", ""] {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let ready = client_on(tx, Some(true), true);
            cx.update(|cx| cx.set_global(ProtocolClientGlobal(ready)));
            win.update(cx, |_, w, cx| sync_at(Some(&path), w, cx))
                .expect("sync");
            cx.run_until_parked();
            let open = cx.read_global::<ProtocolClientGlobal, _>(|g, _| g.0.chat.stored.clone());
            assert_eq!(open, want);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No event has to come first, and the window that is being made counts as the only one.
    #[gpui::test]
    fn the_last_chat_opens_with_the_window(cx: &mut TestAppContext) {
        install_test_guards();
        let options = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, options.clone(), None));
        let dir = std::env::temp_dir().join(format!("wings-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(PREFS_FILE_NAME);
        assert!(last_chat::save(Some(&path), "http://a default", "s-1"));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = client_on(tx, None, false);
        client.phase = Phase::Connecting;
        cx.set_global(ProtocolClientGlobal(client));
        cx.add_window(|w, cx| {
            let ws = Ws::new_for_options(options, w, cx);
            sync_at(Some(&path), w, cx);
            assert!(!is_settled(cx), "it is still to be opened");
            ws
        });
        cx.run_until_parked();
        let open = cx.read_global::<ProtocolClientGlobal, _>(|g, _| g.0.chat.stored.clone());
        assert_eq!(open, "s-1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The chat is there while Wings connects, and goes again only when it should not be.
    #[gpui::test]
    fn launch_opens_the_last_chat_while_connecting(cx: &mut TestAppContext) {
        install_test_guards();
        let options = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, options.clone(), None));
        let dir = std::env::temp_dir().join(format!("wings-early-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(PREFS_FILE_NAME);
        assert!(last_chat::save(Some(&path), "http://a default", "s-1"));
        let win = cx.add_window(|w, cx| Ws::new_for_options(options, w, cx));
        let open = |cx: &mut TestAppContext| {
            win.update(cx, |_, w, cx| sync_at(Some(&path), w, cx))
                .expect("sync");
            cx.run_until_parked();
            cx.read_global::<ProtocolClientGlobal, _>(|g, _| g.0.chat.stored.clone())
        };
        // What was wanted at the last start, what the gateway says now, whether it still has the
        // chat, and what is open while connecting and after.
        let cases = [
            (None, true, true, "s-1", "s-1"),
            (Some(false), true, true, "", "s-1"),
            (Some(true), true, true, "s-1", "s-1"),
            (Some(true), false, true, "s-1", ""),
            (Some(true), true, false, "s-1", ""),
        ];
        for (was, now, exists, early, later) in cases {
            if let Some(was) = was {
                assert!(last_chat::schedule_wanted(
                    Some(&path),
                    "http://a default",
                    was
                ));
            }
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let mut client = client_on(tx, None, false);
            client.phase = Phase::Connecting;
            cx.update(|cx| {
                cx.set_global(ProtocolClientGlobal(client));
                cx.set_global(LastChats::default());
            });
            assert_eq!((open(cx), open(cx)), (early.into(), early.into()));
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.phase = Phase::Online;
                g.0.list_settled = true;
                g.0.resume_last_session = Some(now);
                if !exists {
                    g.0.sessions.clear();
                    g.0.retry = true;
                }
            });
            open(cx);
            assert_eq!(open(cx), later, "{was:?} {now} {exists}");
            assert_eq!(
                last_chat::load_wanted(Some(&path), "http://a default"),
                Some(now)
            );
            assert!(last_chat::save(Some(&path), "http://a default", "s-1"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn last_chat_is_kept_per_agent_and_survives_other_saves() {
        install_test_guards();
        let dir = std::env::temp_dir().join(format!("wings-last-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(PREFS_FILE_NAME);
        let load = |agent: &str| last_chat::load(Some(&path), agent);
        assert!(last_chat::save(Some(&path), "http://a default", "s-1"));
        assert!(last_chat::save(Some(&path), "http://a ops", "s-2"));
        assert!(!last_chat::save(Some(&path), "http://a ops", "bad\nid"));
        assert!(last_chat::schedule_wanted(
            Some(&path),
            "http://a ops",
            true
        ));
        save_to(&path, &UiPrefs::default()).expect("other save");
        assert_eq!(
            last_chat::load_wanted(Some(&path), "http://a ops"),
            Some(true)
        );
        assert_eq!(load("http://a default").as_deref(), Some("s-1"));
        assert_eq!(load("http://a ops").as_deref(), Some("s-2"));
        assert_eq!(load("http://b default"), None);
        for broken in [
            json!([]),
            json!({"http://a ops": 4}),
            json!({"http://a ops": " "}),
        ] {
            let file = json!({ "last_chats": broken });
            std::fs::write(&path, file.to_string()).expect("write");
            assert_eq!(load("http://a ops"), None);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn two_windows_different_chats_do_not_rewrite_prefs_every_sync(cx: &mut TestAppContext) {
        install_test_guards();
        let options = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, options.clone(), None));
        let dir = std::env::temp_dir().join(format!("wings-loop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(PREFS_FILE_NAME);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut live = client_on(tx, Some(true), true);
        live.chat.stored = "s-1".into();
        cx.update(|cx| cx.set_global(ProtocolClientGlobal(live)));
        let w1 = cx.add_window(|w, cx| Ws::new_for_options(options.clone(), w, cx));
        let w2 = cx.add_window(|w, cx| Ws::new_for_options(options, w, cx));
        // Simulate 25 pump ticks where w1 shows s-1 and w2 shows s-2 on the same agent.
        let mut last = None;
        let mut writes = 0usize;
        let mut note = |p: &Path| {
            let now = wings_platform::file_identity(p);
            if now.is_some() && now != last {
                last = now;
                writes += 1;
            }
        };
        for _ in 0..25 {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.chat.stored = "s-1".into());
            w1.update(cx, |_, w, cx| sync_at(Some(&path), w, cx))
                .expect("w1");
            cx.run_until_parked();
            note(&path);
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.chat.stored = "s-2".into());
            w2.update(cx, |_, w, cx| sync_at(Some(&path), w, cx))
                .expect("w2");
            cx.run_until_parked();
            note(&path);
        }
        crate::prefs::flush_pending_saves();
        note(&path);
        assert!(writes <= 1, "expected at most 1 write, got {writes}");
        // Activating the other window switches which chat is remembered.
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.chat.stored = "s-2".into());
        w2.update(cx, |_, w, cx| {
            w.activate_window();
            sync_at(Some(&path), w, cx);
        })
        .expect("w2 active");
        cx.run_until_parked();
        assert_eq!(
            last_chat::load(Some(&path), "http://a default").as_deref(),
            Some("s-2")
        );
        crate::prefs::flush_pending_saves();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        assert_eq!(raw["last_chats"]["http://a default"], "s-2");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
