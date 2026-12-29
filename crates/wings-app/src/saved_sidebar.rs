//! A start shows the sidebar and the last chat as they were, then asks whether they still hold.
//!
//! What is kept, and its limits, is in `core/history/saved_list.rs`. Until the gateway has
//! confirmed the list, a chat of this agent can be read, but mutations of the
//! saved list must wait for the user to ask again.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Context, Global, Window};
use serde_json::{Value, json};
use wings_composer::model::ComposerAction;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase, Written};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::sidebar_model::{PortalProject, SidebarSession};
use wings_sidebar::model::SidebarAction;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::sync::rest;
use crate::live_project::cache::reconnect::ReconnectState;
use crate::live_project::subagent_sidebar_sync::parse_sessions_snapshot;
use crate::live_rest::cond::fetch_sessions_snapshot_conditional;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

type C<'a> = Context<'a, WingsWorkspace>;

/// Changes that come together are written once.
const SETTLE: Duration = Duration::from_millis(250);
/// While a reply streams, its chat changes all the time.
const AT_MOST_EVERY: Duration = Duration::from_secs(5);

/// The app's own part of the saved list.
struct AppPart {
    meta: Vec<SidebarSession>,
    pins: Vec<String>,
    projects: Vec<PortalProject>,
    /// How many chats each agent has.
    counts: HashMap<String, usize>,
}

impl AppPart {
    /// What cannot be read counts as not kept.
    fn read(mut v: Value) -> Self {
        Self {
            meta: serde_json::from_value(v["meta"].take()).unwrap_or_default(),
            pins: serde_json::from_value(v["pins"].take()).unwrap_or_default(),
            projects: serde_json::from_value(v["projects"].take()).unwrap_or_default(),
            counts: serde_json::from_value(v["counts"].take()).unwrap_or_default(),
        }
    }
}

#[derive(Default)]
struct Saving {
    waiting: bool,
    at: Option<Instant>,
    written: Option<Written>,
}

impl Global for Saving {}

/// What the user asked for before the gateway could be asked.
#[derive(Default)]
pub(crate) struct Later {
    open: Option<String>,
    send: Option<(u64, String)>,
}

/// Shows the sidebar and the chat of the last start while the connection is made.
pub(crate) fn show(ws: &mut WingsWorkspace, conn: &Connection, w: &mut Window, cx: &mut C<'_>) {
    let restored = restore(ws, conn, w, cx);
    // This is the dial just handed to the client. Use its existing cache scope only
    // when the client's own saved-list reader admitted rows for this target.
    let client = &cx.global::<Pcg>().0;
    let cached = (restored
        && !conn.oauth
        && client.gateway_url() == Some(conn.url.trim())
        && client.profile() == norm_profile(&conn.profile))
    .then(|| wings_protocol::http_proxy::connection_identity_digest(conn));
    crate::chat_search::expansion::on_dial(ws, cached, cx);
    ws.sync_from_client(w, cx);
    crate::resume_last::on_sync(ws, w, cx);
}

/// Shows what was kept, and starts to compare it with the gateway while the connection is made.
fn restore(ws: &mut WingsWorkspace, conn: &Connection, w: &mut Window, cx: &mut C<'_>) -> bool {
    let http = HttpProxyClient::new(conn.clone()).ok();
    let denied = rest::rest_denied() || wings_protocol::ssh_remote::is_ssh(&conn.url);
    restore_with(ws, http.filter(|_| !denied), w, cx)
}

pub(crate) fn restore_with(
    ws: &mut WingsWorkspace,
    http: Option<HttpProxyClient>,
    w: &mut Window,
    cx: &mut C<'_>,
) -> bool {
    ws.live.later = Later::default();
    let Some(app) = cx.update_global::<Pcg, _>(|g, _| g.0.show_saved_list()) else {
        return false;
    };
    let part = AppPart::read(app);
    let client = &cx.global::<Pcg>().0;
    let prof = norm_profile(client.profile()).to_owned();
    let url = client.gateway_url().map(crate::runtime::redact_display_url);
    let target = ReconnectState::target_key(&ws.workspace.connection_id, &url.unwrap_or_default());
    let live = &mut ws.live;
    live.project_cache.reconnect.set_target(target);
    let meta = &mut live.dirty_refresh.session_meta;
    meta.replace(&prof, part.meta.clone());
    let pins: HashSet<String> = part.pins.into_iter().collect();
    live.cached_pinned.insert(prof.clone(), pins.clone());
    live.cached_projects.insert(prof.clone(), part.projects);
    live.cached_profile_usage = part.counts;
    if let Some(http) = http {
        compare_early(ws, http, prof, part.meta, pins, w, cx);
    }
    true
}

fn compare_early(
    ws: &WingsWorkspace,
    http: HttpProxyClient,
    prof: String,
    shown: Vec<SidebarSession>,
    pins: HashSet<String>,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    let (tx, rx) = async_channel::bounded(1);
    let run = move || {
        let read = fetch_sessions_snapshot_conditional(&http, &prof, false);
        // `None`: it could not be compared yet.
        let found = read.ok().and_then(|(v, _)| v).map(|v| {
            let (now, rows) = parse_sessions_snapshot(&v);
            let differs = now != pins || !rest::same_rows(&shown, &rows, true);
            let names = rows.into_iter().filter_map(|r| Some((r.id, r.preview?)));
            (differs, names.collect::<Vec<_>>())
        });
        let _ = tx.send_blocking(found);
    };
    let thread = std::thread::Builder::new().name("wings-first-list".into());
    if thread.spawn(run).is_err() {
        return;
    }
    cx.update_global::<Pcg, _>(|g, _| g.0.early_check_started());
    let generation = ws.live.connection_generation;
    cx.spawn_in(window, async move |ws, cx| {
        let found = rx.recv().await.ok().flatten();
        let _ = ws.update_in(cx, |ws, window, cx| {
            let differs = found.as_ref().is_some_and(|(differs, _)| *differs);
            if ws.live.connection_generation != generation
                || !cx.update_global::<Pcg, _>(|g, _| g.0.early_check_done(differs))
            {
                return;
            }
            match found {
                Some((_, names)) => rest::confirm_early(ws, &names, window, cx),
                None => rest::check_list(ws, None, window, cx),
            }
        });
    })
    .detach();
}

/// Without the first messages that untitled chats are called by.
fn bare(row: &SidebarSession) -> SidebarSession {
    SidebarSession {
        preview: None,
        first_branch_message: None,
        is_active: false,
        running: false,
        ..row.clone()
    }
}

fn app_part(ws: &WingsWorkspace, client: &Client) -> Value {
    let prof = norm_profile(client.profile());
    let live = &ws.live;
    let mut pins: Vec<String> = Vec::new();
    pins.extend(live.cached_pinned.get(prof).into_iter().flatten().cloned());
    pins.sort_unstable();
    let projects = live.cached_projects.get(prof).cloned().unwrap_or_default();
    let rows = live.dirty_refresh.session_meta.for_profile(prof);
    let meta: Vec<_> = rows.iter().map(bare).collect();
    // In a fixed order, so that an unchanged list is not written again.
    let counts: BTreeMap<_, _> = live.cached_profile_usage.iter().collect();
    json!({"meta": meta, "pins": pins, "projects": projects, "counts": counts})
}

fn save(ws: &WingsWorkspace, cx: &mut App) {
    let saving = cx.default_global::<Saving>();
    saving.waiting = false;
    saving.at = Some(Instant::now());
    let last = saving.written.clone();
    let client = &cx.global::<Pcg>().0;
    let Some(image) = client.list_image(app_part(ws, client)) else {
        return;
    };
    let written = cx
        .background_executor()
        .spawn(async move { image.write(last) });
    cx.spawn(async move |cx| {
        let written = written.await;
        cx.update(|cx| cx.default_global::<Saving>().written = Some(written));
    })
    .detach();
}

/// Keeps the list for the next start, and does what had to wait.
pub(crate) fn on_sync(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut C<'_>) {
    if ws.options.state_preset.is_some() || !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    do_later(ws, window, cx);
    let client = &cx.global::<Pcg>().0;
    if client.phase != Phase::Online || !client.keeps_chats() {
        return;
    }
    let saving = cx.default_global::<Saving>();
    if std::mem::replace(&mut saving.waiting, true) {
        return;
    }
    let since = saving.at.map_or(AT_MOST_EVERY, |at| at.elapsed());
    let wait = SETTLE.max(AT_MOST_EVERY.saturating_sub(since));
    cx.spawn(async move |ws, cx| {
        cx.background_executor().timer(wait).await;
        if ws.update(cx, |ws, cx| save(ws, cx)).is_err() {
            cx.update(|cx| cx.default_global::<Saving>().waiting = false);
        }
    })
    .detach();
}

fn do_later(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut C<'_>) {
    let client = &cx.global::<Pcg>().0;
    if !client.chats_unconfirmed()
        && let Some(id) = ws.live.later.open.take()
        && client.sessions.iter().any(|s| s.id == id)
    {
        cx.defer_in(window, move |ws, window, cx| {
            ws.handle_sidebar_action(SidebarAction::SelectSession(id), window, cx);
        });
        return;
    }
    let Some((view, text)) = &ws.live.later.send else {
        return;
    };
    let client = &cx.global::<Pcg>().0;
    let displayed = crate::workspace::draft_store::displayed_view_id(ws);
    let tab = crate::live_client::helpers::displayed_tab(client, displayed);
    if tab.is_none_or(|t| t.view_id != *view) || ws.workspace.composer.text != *text {
        // Edited or left: the user decides again.
        ws.live.later.send = None;
        return;
    }
    let unconfirmed = tab.is_some_and(|t| t.history.is_unconfirmed());
    let online = tab.is_some_and(|t| client.phase_for(t) == Phase::Online);
    let ready = online && !client.opening_tab(*view) && !unconfirmed;
    if ready && !ws.workspace.composer.send_disabled {
        let sent = ws.live.later.send.take();
        cx.defer_in(window, move |ws, window, cx| {
            let displayed = crate::workspace::draft_store::displayed_view_id(ws);
            let same_view = cx
                .try_global::<Pcg>()
                .and_then(|g| crate::live_client::helpers::displayed_tab(&g.0, displayed))
                .is_some_and(|t| sent.as_ref().is_some_and(|(v, _)| t.view_id == *v));
            if same_view && sent.is_some_and(|(_, text)| ws.workspace.composer.text == text) {
                ws.handle_composer_action_in(ComposerAction::Submit, window, cx);
            }
        });
    }
}

/// Send was asked for while the chat is still being connected: it happens when it can. Returns
/// `false` when nothing is in the way, or when there is no connection to wait for.
pub(crate) fn send_later(ws: &mut WingsWorkspace, cx: &App) -> bool {
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return false;
    };
    let displayed = crate::workspace::draft_store::displayed_view_id(ws);
    let Some(tab) = crate::live_client::helpers::displayed_tab(client, displayed) else {
        return false;
    };
    // A stored chat has its own queue. Do not also remember Enter here:
    // leaving the tab or typing the next draft must not cancel this message.
    if client.can_queue_while_opening(tab) {
        ws.live.later.send = None;
        return false;
    }
    let phase = client.phase_for(tab);
    let soon = !client.tab_recovery_restarting(tab)
        && (phase == Phase::Connecting
            || (phase == Phase::Online
                && (client.opening_tab(tab.view_id) || tab.history.is_unconfirmed())));
    let composer = &ws.workspace.composer;
    if !soon || !ws.is_live_mode() || !composer.has_payload() {
        return false;
    }
    ws.live.later.send = Some((tab.view_id, composer.text.clone()));
    true
}

/// Whether `action` has to wait because it is about a chat or an agent that may be gone.
pub(crate) fn holds(ws: &mut WingsWorkspace, action: &SidebarAction, cx: &App) -> bool {
    use SidebarAction as Sa;
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return false;
    };
    if !ws.is_live_mode() || !client.list_unconfirmed() {
        return false;
    }
    if !client.chats_unconfirmed() {
        // The chats are the gateway's; only the agents may still be gone.
        return matches!(
            action,
            Sa::SelectAgent(_)
                | Sa::SelectAgentInNewTab(_)
                | Sa::NewChatForAgent(_)
                | Sa::NewChatTabForAgent(_)
                | Sa::OpenAgentMenu(..)
                | Sa::OpenAgentActions(..)
                | Sa::ProfileMenu(_)
        );
    }
    if let Sa::SelectSession(id) = action {
        if (matches!(client.phase, Phase::Connecting | Phase::Online)
            || (client.phase == Phase::Lost && client.tab_recovery_retryable(client)))
            && crate::chat_search::owner_of(ws, id) == client.profile()
            && client.sessions.iter().any(|s| s.id == *id)
        {
            ws.live.later.open = None;
            return false;
        }
        let here = ws.workspace.active_session_id.as_ref() == Some(id);
        ws.live.later.open = (!here).then(|| id.clone());
        return true;
    }
    matches!(
        action,
        Sa::SelectAgent(_)
            | Sa::SelectAgentInNewTab(_)
            | Sa::NewChatForAgent(_)
            | Sa::NewChatTabForAgent(_)
            | Sa::OpenAgentMenu(..)
            | Sa::OpenAgentActions(..)
            | Sa::ProfileMenu(_)
            | Sa::OpenProjectMenu(_)
            | Sa::Project(_)
            | Sa::OpenSessionInNewTab(_)
            | Sa::OpenSessionInNewWindow(_)
            | Sa::OpenSessionInTerminal(_)
            | Sa::TogglePin(_)
            | Sa::SetPinned { .. }
            | Sa::OpenUnpinContextMenu { .. }
            | Sa::UnpinOwnedSession { .. }
            | Sa::ToggleUnread(_)
            | Sa::RenameSession(_)
            | Sa::DeleteSession(_)
            | Sa::ArchiveSession(_)
            | Sa::UnarchiveSession(_)
            | Sa::BranchSession(_)
            | Sa::ExportSession(_)
            | Sa::ExportSessionOwned(..)
            | Sa::ReloadSession(_)
            | Sa::ReloadSessionOwned(..)
            | Sa::SetSessionColor { .. }
            | Sa::MoveSessionToProject { .. }
            | Sa::OpenContextMenu { .. }
            | Sa::OpenOwnedContextMenu(..)
    )
}
