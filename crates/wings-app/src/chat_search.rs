//! Chat search in the sidebar and the command palette.
//!
//! Loaded chats match at once. After a short pause every agent of this machine is searched by
//! title, id and message text, archived chats included (`use-simplified-session-search.ts`).
//! A newer query cancels the one before it, and a repeated query is answered from memory.

use std::collections::VecDeque;
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{App, BorrowAppContext, Context, Keystroke, Task, Window};
use serde_json::Value;
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::sidebar_model::{normalize_pin_connection_id, session_owner_connection};
use wings_shell::model::{CHAT_COMMAND_PREFIX, CommandItem, NavDestination};
use wings_sidebar::chat_list::{SearchDestination, SearchTarget};
use wings_sidebar::model::{ChatListAction, ChatRowModel, SidebarAction};

use crate::fixture_parse::format_relative_time;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::sync::{conn_key, older, removed, rest_client};
#[cfg(test)]
use crate::live_rest::proxy_get;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;

/// Main's `SEARCH_DEBOUNCE_MS`.
pub(crate) const SEARCH_DEBOUNCE: Duration = Duration::from_millis(200);
/// A repeated query within this time is not sent again.
const KEEP_ANSWERS: Duration = Duration::from_secs(30);
const MAX_ANSWERS: usize = 16;
const MAX_PARALLEL: usize = 4;
/// Loaded chats and server results the palette lists for one query.
const PALETTE_CHATS: usize = 20;
/// An agent's own chat has its row on the agent card and opens differently.
const CANONICAL_CHAT_TITLE: &str = "Bot Chat";

#[derive(Clone, Debug, Default)]
struct Answer {
    /// Each chat found, and the text that matched for lists that show it.
    rows: Vec<(ChatRowModel, String)>,
    /// No agent could be searched.
    failed: bool,
}

/// One search box. Dropping the task and raising the flag cancels its running search.
#[derive(Default)]
struct SearchBox {
    query: String,
    task: Option<Task<()>>,
    cancel: Arc<AtomicBool>,
    /// Last displayed `(query, rows)` so a narrowing refinement keeps still-matching rows visible
    /// while the server search runs.
    last_rows: (String, run::HitRows),
}

impl SearchBox {
    /// Moves on to `query`, canceling the search before it. `false` when it is the same one.
    fn turn_to(&mut self, query: &str) -> bool {
        if self.query == query {
            return false;
        }
        query.clone_into(&mut self.query);
        self.task = None;
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        if query.is_empty() {
            self.last_rows = Default::default();
        }
        true
    }
}

/// The window's search boxes and the answers they share.
#[derive(Default)]
pub(crate) struct ChatSearches {
    connection_id: String,
    generation: u64,
    /// Only set during synchronous dispatch of a specific search result. An
    /// unrelated bare-id action must never inherit the keyboard cursor's agent.
    opening: Option<SearchTarget>,
    /// Temporary `(session_id, profile)` override for synchronous `@session:` chip opens.
    ref_opening: Option<(String, String)>,
    /// `(connection_generation, view_id)` pairs opened via `@session:` chip pills so a
    /// dual-witness missing-chat transition without a saved draft still shows a clear toast.
    ref_open_views: Vec<(u64, u64)>,
    sidebar: SearchBox,
    palette: SearchBox,
    answers: VecDeque<(String, Instant, Answer)>,
    answers_profiles: Vec<String>,
    profile_answers: run::ProfileCache,
    expansion: expansion::Binding,
    input: Option<input::SidebarSearchInput>,
}

impl ChatSearches {
    pub(crate) fn input(&self) -> Option<gpui::Entity<wings_composer::ComposerInput>> {
        self.input.as_ref().map(input::SidebarSearchInput::entity)
    }

    fn current(&self, ws: &WingsWorkspace) -> bool {
        self.connection_id == ws.workspace.connection_id
            && self.generation == ws.live.connection_generation
    }

    fn recall(&mut self, query: &str) -> Option<Answer> {
        self.answers
            .retain(|(_, at, _)| at.elapsed() < KEEP_ANSWERS);
        let hit = self.answers.iter().find(|(q, ..)| q == query)?;
        Some(hit.2.clone())
    }

    fn remember(&mut self, query: String, answer: &Answer) {
        if answer.failed {
            return;
        }
        self.answers.retain(|(q, ..)| *q != query);
        if self.answers.len() == MAX_ANSWERS {
            self.answers.pop_front();
        }
        self.answers
            .push_back((query, Instant::now(), answer.clone()));
    }

    fn remember_for(&mut self, query: String, profiles: &[String], answer: &Answer) {
        if self.answers_profiles != profiles {
            self.answers.clear();
            self.answers_profiles.clear();
            self.answers_profiles.extend_from_slice(profiles);
        }
        self.remember(query, answer);
    }
}

/// Drops removed chats from what is shown, and every remembered answer: asking again tells
/// whether the chat is gone or only archived.
pub(crate) fn forget_removed(ws: &mut WingsWorkspace, removed: &[String]) {
    ws.live.chat_searches.answers.clear();
    ws.live.chat_searches.profile_answers.clear();
    ws.live
        .chat_searches
        .sidebar
        .last_rows
        .1
        .retain(|(r, _)| !removed.contains(&r.id));
    ws.live
        .chat_searches
        .palette
        .last_rows
        .1
        .retain(|(r, _)| !removed.contains(&r.id));
    let rows = &mut ws.workspace.sidebar.chat_list.search.rows;
    rows.retain(|r| !removed.contains(&r.id));
}

/// Records a chat archived or deleted here, so answers already on their way leave it out.
pub(crate) fn note_removed(ws: &mut WingsWorkspace, profile: &str, sid: &str, cx: &mut App) {
    let ids = [sid.to_owned()];
    forget_removed(ws, &ids);
    for ((p, _), rows) in &mut ws.live.cached_project_sessions {
        if norm_profile(p) == norm_profile(profile) {
            rows.retain(|r| r.id != sid);
        }
    }
    if let Some(key) = conn_key(ws, cx) {
        removed::note(&key, profile, &ids, cx);
    }
}

fn now_epoch_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or_default()
}

/// Turns one search hit into a sidebar row and its matching text.
fn row_from_hit(
    hit: &Value,
    profile: &str,
    connection: &str,
    now: i64,
) -> Option<(ChatRowModel, String)> {
    let text = |k: &str| hit[k].as_str().map(str::trim).filter(|s| !s.is_empty());
    let id = text("session_id").or_else(|| text("id"))?;
    let title = text("title").unwrap_or_default();
    if title == CANONICAL_CHAT_TITLE {
        return None;
    }
    // The server wraps the matching words in markers.
    let snippet = text("snippet")
        .unwrap_or_default()
        .replace(">>>", "")
        .replace("<<<", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let started = hit["session_started"].as_f64().unwrap_or_default();
    let active = hit["last_active"].as_f64().unwrap_or(started);
    let archived = hit["archived"] == true || hit["archived"] == 1;
    let row = ChatRowModel {
        id: id.to_owned(),
        title: if title.is_empty() { &snippet } else { title }.to_owned(),
        relative_time: format_relative_time(active, now),
        archived,
        archived_tag: archived,
        unread: hit["unread"] == true,
        status_label: archived.then(|| strings::DESKTOP_ARCHIVED.to_owned()),
        source: text("source").unwrap_or_default().to_owned(),
        created_at_bits: started.to_bits(),
        updated_at_bits: active.to_bits(),
        lineage_root_id: text("lineage_root")
            .or_else(|| text("_lineage_root_id"))
            .map(str::to_owned),
        connection_id: Some(connection.to_owned()),
        profile: Some(text("profile").unwrap_or(profile).to_owned()),
        preview: text("preview").map(str::to_owned),
        cwd: text("cwd").map(str::to_owned),
        git_branch: text("git_branch").map(str::to_owned),
        ..ChatRowModel::default()
    };
    Some((row, snippet))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Sidebar,
    Palette,
}

fn search_box(ws: &mut WingsWorkspace, place: Place) -> &mut SearchBox {
    match place {
        Place::Sidebar => &mut ws.live.chat_searches.sidebar,
        Place::Palette => &mut ws.live.chat_searches.palette,
    }
}

/// Syncs the embedded sidebar search [`ComposerInput`] and both search fields on render frames.
pub(crate) fn sync_for_render_in(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    input::sync(ws, window, cx);
    sync_for_render(ws, cx);
}

/// Follows only the sidebar search field (used by the embedded input's `Changed` handler
/// so typing avoids a full workspace render).
pub(crate) fn sync_sidebar(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    expansion::sync(ws, cx);
    let sidebar = ws.workspace.sidebar.search_query.trim();
    let searches = &ws.live.chat_searches;
    if searches.sidebar.query == sidebar && searches.current(ws) {
        return;
    }
    let http = rest_client(ws);
    sync_with_http(ws, http, cx);
}

/// Follows both search fields without rebuilding the search scope on idle frames.
pub(crate) fn sync_for_render(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    expansion::sync(ws, cx);
    let sidebar = ws.workspace.sidebar.search_query.trim();
    let palette = palette_query(ws);
    let searches = &ws.live.chat_searches;
    if searches.sidebar.query == sidebar
        && searches.palette.query == palette
        && searches.current(ws)
    {
        return;
    }
    let http = rest_client(ws);
    sync_with_http(ws, http, cx);
}

fn palette_query(ws: &WingsWorkspace) -> &str {
    if ws.shell.command_palette_open {
        ws.shell.command_query.trim()
    } else {
        ""
    }
}

pub(crate) fn sync_with_http(
    ws: &mut WingsWorkspace,
    http: Option<HttpProxyClient>,
    cx: &mut Context<WingsWorkspace>,
) {
    // A reconnect can reuse both the connection id and query. Never reuse the
    // old answer, pending worker or result cursor in the new generation.
    if !ws.live.chat_searches.current(ws) {
        let searches = &mut ws.live.chat_searches;
        searches.sidebar.turn_to("");
        searches.palette.turn_to("");
        searches.sidebar.last_rows = Default::default();
        searches.palette.last_rows = Default::default();
        searches.answers.clear();
        searches.answers_profiles.clear();
        searches.profile_answers.clear();
        searches
            .connection_id
            .clone_from(&ws.workspace.connection_id);
        searches.generation = ws.live.connection_generation;
        ws.workspace.sidebar.chat_list.search = Default::default();
    }
    let query = ws.workspace.sidebar.search_query.trim().to_owned();
    ws.workspace.sidebar.chat_list.search.generation = ws.live.connection_generation;
    if ws.live.chat_searches.sidebar.turn_to(&query) {
        start(ws, Place::Sidebar, query, http.clone(), cx);
    }
    let query = palette_query(ws).to_owned();
    if ws.live.chat_searches.palette.turn_to(&query) {
        show_palette_chats(ws, &query, None);
        start(ws, Place::Palette, query, http, cx);
    }
}

fn start(
    ws: &mut WingsWorkspace,
    place: Place,
    query: String,
    http: Option<HttpProxyClient>,
    cx: &mut Context<WingsWorkspace>,
) {
    let prev = std::mem::take(&mut search_box(ws, place).last_rows);
    if query.is_empty() || ws.connection_mode != ConnectionMode::Connected {
        return;
    }
    let profiles: Vec<String> = ws
        .workspace
        .sidebar
        .visible_agents()
        .into_iter()
        .map(|a| a.profile.clone())
        .collect();
    if ws.live.chat_searches.answers_profiles == profiles
        && let Some(answer) = ws.live.chat_searches.recall(&query)
    {
        return show(ws, place, &query, answer, cx);
    }
    let Some(http) = http else {
        return;
    };
    let Some(key) = conn_key(ws, cx).filter(|_| !profiles.is_empty()) else {
        return;
    };
    let slots = run::build_slots(
        &mut ws.live.chat_searches.profile_answers,
        &profiles,
        &query,
        prev,
    );
    let pending_order = run::dispatch_order(&profiles, &slots, &ws.workspace.active_profile);
    if pending_order.is_empty() {
        let answer = run::assemble(&slots, true);
        return show(ws, place, &query, answer, cx);
    }
    let initial = run::assemble(&slots, false);
    show_with_pending(ws, place, &query, initial, true, cx);

    let job = run::SearchJob {
        place,
        query,
        profiles,
        pending_order,
        slots,
        http,
        key,
        connection: ws.workspace.connection_id.clone(),
        generation: ws.live.connection_generation,
        cancel: Arc::clone(&search_box(ws, place).cancel),
    };
    let task = run::spawn_search(job, cx);
    search_box(ws, place).task = Some(task);
}

fn show(ws: &mut WingsWorkspace, place: Place, query: &str, answer: Answer, cx: &App) {
    show_with_pending(ws, place, query, answer, false, cx);
}

fn show_with_pending(
    ws: &mut WingsWorkspace,
    place: Place,
    query: &str,
    answer: Answer,
    pending: bool,
    cx: &App,
) {
    search_box(ws, place).last_rows = (query.to_owned(), answer.rows.clone());
    match place {
        Place::Sidebar => {
            let mut rows: Vec<ChatRowModel> = answer.rows.into_iter().map(|(r, _)| r).collect();
            let active = ws.workspace.active_session_id.as_deref();
            let connection = normalize_pin_connection_id(Some(&ws.workspace.connection_id));
            for row in &mut rows {
                row.selected =
                    session_owner_connection(row.connection_id.as_deref(), Some(connection))
                        == connection
                        && row.profile.as_deref().is_some_and(|p| {
                            norm_profile(p) == norm_profile(&ws.workspace.active_profile)
                        })
                        && active.is_some_and(|id| row.matches_stored_id(id));
            }
            let search = &mut ws.workspace.sidebar.chat_list.search;
            (search.pending, search.failed, search.rows) = (pending, answer.failed, rows);
            crate::live_project::live_sidebar_hydrate::row_work::hydrate_arrived(
                &mut ws.workspace,
                cx,
            );
        }
        Place::Palette => show_palette_chats(ws, query, Some(&answer)),
    }
}

/// `20261222_153000_a1b2c3`, the shape of a chat id (`SESSION_ID_RE`).
fn is_chat_id(text: &str) -> bool {
    let parts: Vec<&str> = text.split('_').collect();
    let digits = |s: &str, n| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    matches!(parts[..], [day, time, rest] if digits(day, 8)
        && digits(time, 6)
        && rest.len() == 6
        && rest.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Lists matching chats after the palette's commands: loaded ones, then what the server found.
fn show_palette_chats(ws: &mut WingsWorkspace, query: &str, answer: Option<&Answer>) {
    let mut chats: Vec<(ChatRowModel, String)> = ws
        .workspace
        .sidebar
        .find_chats(query, PALETTE_CHATS)
        .into_iter()
        .map(|r| (r.clone(), String::new()))
        .collect();
    let same_owner = |a: Option<&str>, b: Option<&str>| {
        norm_profile(a.unwrap_or_default()) == norm_profile(b.unwrap_or_default())
    };
    let same_row = |a: &ChatRowModel, b: &ChatRowModel| {
        same_owner(a.profile.as_deref(), b.profile.as_deref())
            && (a.matches_stored_id(&b.id)
                || b.matches_stored_id(&a.id)
                || a.lineage_root_id
                    .as_deref()
                    .is_some_and(|root| b.matches_stored_id(root)))
    };
    if let Some(answer) = answer {
        for (row, snippet) in &answer.rows {
            if chats.len() >= 2 * PALETTE_CHATS {
                break;
            }
            if !chats.iter().any(|(r, _)| same_row(r, row)) {
                chats.push((row.clone(), snippet.clone()));
            }
        }
    }
    let commands = &mut ws.shell.commands;
    commands.retain(|c| !c.id.starts_with(CHAT_COMMAND_PREFIX));
    if is_chat_id(query) && !chats.iter().any(|(r, _)| r.matches_stored_id(query)) {
        // A pasted id opens its chat even when nothing lists it.
        commands.push(CommandItem {
            category: Some(strings::COMMAND_CENTER_SECTIONS_SESSIONS.to_owned()),
            icon: Some(Icon::Comment),
            ..CommandItem::new(
                format!("{CHAT_COMMAND_PREFIX}\x1f{query}"),
                format!("{} {query}", strings::COMMAND_CENTER_GO_TO_SESSION),
            )
        });
    }
    commands.extend(chats.into_iter().map(|(row, snippet)| {
        let profile = row.profile.as_deref().unwrap_or_default();
        let group = if row.archived {
            strings::COMMAND_CENTER_ARCHIVED_CHATS
        } else {
            strings::COMMAND_CENTER_SECTIONS_SESSIONS
        };
        let glyph = if row.archived {
            Icon::Archive
        } else if row.pinned {
            Icon::Pin
        } else {
            Icon::Comment
        };
        CommandItem {
            category: Some(group.to_owned()),
            description: Some(snippet).filter(|s| !s.is_empty() && *s != row.title),
            icon: Some(glyph),
            ..CommandItem::new(
                format!("{CHAT_COMMAND_PREFIX}{profile}\x1f{}", row.id),
                row.display_title(),
            )
        }
    }));
}

/// Runs a palette command that names a chat. `false` when it is not one.
pub(crate) fn run_palette_chat(
    ws: &mut WingsWorkspace,
    command: &str,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let target = command
        .strip_prefix(CHAT_COMMAND_PREFIX)
        .and_then(|rest| rest.split_once('\x1f'));
    let Some((profile, id)) = target else {
        return false;
    };
    let profile = if profile.is_empty() {
        ws.workspace.active_profile.clone()
    } else {
        profile.to_owned()
    };
    ws.cancel_voice();
    if ws.is_live_mode() && cx.has_global::<Pcg>() {
        ws.flush_live_draft_now(cx);
        cx.update_global::<Pcg, _>(|g, _| g.0.open_session_in_new_tab(&profile, id));
        ws.sync_live_after(w, cx);
    } else {
        ws.workspace.select_session(Some(id), Some(&mut ws.shell));
    }
    ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
    true
}

/// Applies a chat list action: folding is local, older chats come from the server.
pub(crate) fn run_list_action(
    ws: &mut WingsWorkspace,
    action: ChatListAction,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    match action {
        ChatListAction::OpenSearchResult {
            destination,
            target,
            generation,
            pinned,
        } => {
            if generation != ws.live.connection_generation
                || (destination != SearchDestination::Current && target.id.trim() != target.id)
                || !ws.live.chat_searches.current(ws)
                || !ws.workspace.sidebar.contains_search_row(&target, pinned)
            {
                return;
            }
            crate::read_ahead::point_at(ws, None, w, cx);
            ws.subagent_hover.clear();
            open_result(ws, target, destination, w, cx);
        }
        ChatListAction::LoadOlderInProject {
            ref profile,
            ref project_id,
        } => {
            if ws
                .workspace
                .sidebar
                .apply(SidebarAction::ChatList(action.clone()))
            {
                cx.notify();
            }
            older::load_older_in_project(ws, profile, project_id, w, cx);
        }
        _ => {
            if expansion::apply(ws, &action, w, cx) {
                cx.notify();
                if matches!(action, ChatListAction::LoadOlder(_)) {
                    older::load_older(ws, w, cx);
                }
            }
        }
    }
}

/// Only a validated, synchronously dispatched result has a captured owner.
pub(crate) fn opening_owner<'a>(ws: &'a WingsWorkspace, id: &str) -> Option<&'a str> {
    if let Some((ref_id, ref_profile)) = &ws.live.chat_searches.ref_opening
        && ref_id == id
    {
        return Some(ref_profile.as_str());
    }
    ws.live
        .chat_searches
        .opening
        .as_ref()
        .filter(|target| target.id == id)
        .map(|target| target.profile.as_str())
}

/// Runs `f` while pinning the owning `profile` for a synchronous `@session:` open of `id`.
pub(crate) fn with_opening_owner<R>(
    ws: &mut WingsWorkspace,
    id: &str,
    profile: &str,
    f: impl FnOnce(&mut WingsWorkspace) -> R,
) -> R {
    let prev = ws
        .live
        .chat_searches
        .ref_opening
        .replace((id.to_owned(), profile.to_owned()));
    let out = f(ws);
    ws.live.chat_searches.ref_opening = prev;
    out
}

/// Records `view_id` as opened from a `@session:` chip pill on the current connection generation.
pub(crate) fn note_ref_open_view(ws: &mut WingsWorkspace, view_id: u64) {
    let gen_id = ws.live.connection_generation;
    let views = &mut ws.live.chat_searches.ref_open_views;
    views.retain(|&(g, v)| g == gen_id && v != view_id);
    if views.len() >= 16 {
        views.remove(0);
    }
    views.push((gen_id, view_id));
}

/// Returns `true` and removes `view_id` if it was opened from a `@session:` chip on this connection.
pub(crate) fn take_ref_open_view(ws: &mut WingsWorkspace, view_id: u64) -> bool {
    let gen_id = ws.live.connection_generation;
    let views = &mut ws.live.chat_searches.ref_open_views;
    let had = views.iter().any(|&(g, v)| g == gen_id && v == view_id);
    views.retain(|&(g, v)| g == gen_id && v != view_id);
    had
}

/// The agent whose chat `id` is: a search result may belong to another agent than the open one.
pub(crate) fn owner_of(ws: &WingsWorkspace, id: &str) -> String {
    opening_owner(ws, id)
        .or_else(|| ws.workspace.sidebar.search_result_owner(id))
        .unwrap_or(&ws.workspace.active_profile)
        .to_owned()
}

/// Use the ordinary session switch (draft flush, history, focus, etc.) while
/// carrying the owner across its legacy id-only action.
fn open_result(
    ws: &mut WingsWorkspace,
    target: SearchTarget,
    destination: SearchDestination,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if target.connection_id != normalize_pin_connection_id(Some(&ws.workspace.connection_id)) {
        return;
    }
    if ws.is_live_mode() {
        // The reconnect queue stores only an id and cannot replay another agent's choice.
        if let Some(client) = cx.try_global::<Pcg>()
            && target.profile != client.0.profile()
            && (client.0.chats_unconfirmed()
                || (destination != SearchDestination::Current
                    && !client.0.agent_available(&target.profile)))
        {
            return;
        }
    } else if ws
        .workspace
        .sessions
        .get(&target.id)
        .is_some_and(|r| r.profile != target.profile)
    {
        return;
    }
    let action = match destination {
        SearchDestination::Current => SidebarAction::SelectSession(target.id.clone()),
        SearchDestination::NewTab => SidebarAction::OpenSessionInNewTab(target.id.clone()),
        SearchDestination::NewWindow => SidebarAction::OpenSessionInNewWindow(target.id.clone()),
    };
    let previous = ws.live.chat_searches.opening.replace(target);
    ws.handle_sidebar_action(action, w, cx);
    ws.live.chat_searches.opening = previous;
}

/// GPUI constructs the window on a later turn. Carry the captured owner and
/// recheck the source connection before selecting a tab, not the active agent
/// at window creation time. A failed open must not fall back to a bare id.
pub(crate) struct SearchWindow {
    source: gpui::WeakEntity<WingsWorkspace>,
    generation: u64,
    target: SearchTarget,
}

impl SearchWindow {
    pub(crate) fn capture(
        ws: &WingsWorkspace,
        id: &str,
        cx: &Context<WingsWorkspace>,
    ) -> Option<Self> {
        let target = ws
            .live
            .chat_searches
            .opening
            .as_ref()
            .filter(|t| t.id == id)?;
        Some(Self {
            source: cx.weak_entity(),
            generation: ws.live.connection_generation,
            target: target.clone(),
        })
    }

    pub(crate) fn show(
        self,
        ws: &mut WingsWorkspace,
        w: &mut Window,
        cx: &mut Context<WingsWorkspace>,
    ) {
        let current = self.source.upgrade().is_some_and(|source| {
            let source = source.read(cx);
            source.live.connection_generation == self.generation
                && source.live.chat_searches.current(source)
                && normalize_pin_connection_id(Some(&source.workspace.connection_id))
                    == self.target.connection_id
                && source.is_live_online(cx)
        });
        if !current {
            return w.remove_window();
        }
        let Some((prev, view)) = cx.update_global::<Pcg, _>(|g, _| {
            let c = &mut g.0;
            let prev = c.tabs.get(c.selected)?.view_id;
            if c.chats_unconfirmed()
                || !c.open_session_in_new_tab(&self.target.profile, &self.target.id)
            {
                return None;
            }
            Some((prev, c.tabs[c.selected].view_id))
        }) else {
            return w.remove_window();
        };
        crate::bootstrap::perf_log::begin_session_switch(&self.target.id);
        crate::window_tabs::claim(view, cx);
        crate::window_tabs::show_apart(ws, Some(prev), w, cx);
    }
}

/// Arrow keys walk the sidebar's results and Enter opens one. `false` leaves the key to the field.
pub(crate) fn handle_key(
    ws: &mut WingsWorkspace,
    ks: &Keystroke,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if ks.modifiers.modified() || !ws.workspace.sidebar.is_searching() {
        return false;
    }
    match ks.key.as_str() {
        "down" | "up" => {
            if ws.workspace.sidebar.move_search_cursor(ks.key == "down") {
                cx.notify();
            }
        }
        "enter" => {
            if let Some(target) = ws.workspace.sidebar.owned_search_target() {
                open_result(ws, target, SearchDestination::Current, w, cx);
            }
        }
        _ => return false,
    }
    true
}

#[path = "chat_expansion.rs"]
pub(crate) mod expansion;
#[cfg(test)]
#[path = "chat_expansion_tests.rs"]
mod expansion_tests;
#[path = "sidebar_search_input.rs"]
pub(crate) mod input;
#[path = "chat_search_run.rs"]
mod run;
#[cfg(test)]
#[path = "chat_search_speed_tests.rs"]
mod speed_tests;
#[cfg(test)]
#[path = "chat_search_tests.rs"]
mod tests;
