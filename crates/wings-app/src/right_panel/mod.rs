//! Docked right-hand tool panel: a tab row over the tools that work on the chat's workspace.
//!
//! State lives with each window's browser pane. A tool in front covers the Browser or Screen
//! pane without closing it; opening a page brings the Browser forward again. Tabs belong to the
//! chat they were opened in and return with it.

pub(crate) mod artifacts;
pub(crate) mod confirm;
pub(crate) mod files;
mod freshness;
pub(crate) mod keys;
mod overview_item;
pub(crate) mod panel_sel;
mod persist;
pub(crate) mod review;
mod tabs;
pub(crate) mod terminal;
pub(crate) mod view;

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::{App, Context, FocusHandle, Task, Window};
use serde_json::Value;
use wings_shell::frame::{MAX_RIGHT_PANE_WIDTH, MIN_RIGHT_PANE_WIDTH};
use wings_shell::model::ToastTone;

pub(crate) use confirm::attach_confirm;
pub(crate) use overview_item::open_overview_item;
pub(crate) use tabs::open_add_menu;
pub(crate) use view::attach_right_slot;

use crate::live_rest_ext::RestTarget;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::browser_pane::{RightPaneMode, bot_screen};
use crate::workspace_actions::session_actions::project_crud::open_terminal_glue as otg;

pub(crate) type Ws = WingsWorkspace;
pub(crate) type Cx<'a> = Context<'a, Ws>;

/// Default panel width (`tokens/space.css --portal-tool-panel-width`, 23.75rem).
pub(crate) const DEFAULT_WIDTH: f32 = 380.0;
const SAVE_DELAY: Duration = Duration::from_millis(300);

/// A tool the panel can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    Files,
    Terminal,
    Review,
    /// The artifacts opened from the chat, one tab each.
    Artifact,
}

impl Tool {
    /// The tools the panel offers and remembers. Artifacts are opened from their cards.
    pub(crate) const ALL: &'static [Self] = &[Self::Files, Self::Terminal, Self::Review];

    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Terminal => "terminal",
            Self::Review => "review",
            Self::Artifact => "artifact",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|t| t.key() == key)
    }
}

/// Tabs open for one chat, and the tool in front of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Layout {
    pub(crate) tabs: Vec<Tool>,
    pub(crate) front: Option<Tool>,
}

impl Layout {
    fn add(&mut self, tool: Tool) {
        if !self.tabs.contains(&tool) {
            self.tabs.push(tool);
        }
    }

    /// Follows whether the chat has artifacts open.
    fn keep_artifacts(&mut self, open: bool) {
        if open {
            self.add(Tool::Artifact);
        } else {
            self.tabs.retain(|t| *t != Tool::Artifact);
            self.front = self.front.filter(|t| *t != Tool::Artifact);
        }
    }
}

/// The chat a tool works for: which gateway, profile, and folder its requests belong to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Scope {
    generation: u64,
    connection: String,
    profile: String,
    chat: String,
    /// The chat has been saved by the gateway, so its tabs are worth remembering.
    saved: bool,
    tab: Option<String>,
    view: Option<(u64, u64)>,
    session_id: Option<String>,
    // Host identity only. Whether this connection is local can change without a new tab.
    remote: bool,
    pub(crate) cwd: Option<String>,
}

impl Scope {
    fn capture(ws: &Ws, cx: &App) -> Self {
        let tab = ws.shell.active_tab().map(|t| t.id.clone());
        let session = ws.workspace.active_session_id.clone();
        let id = session.clone().or_else(|| tab.clone()).unwrap_or_default();
        // Only a projected timeline owns file requests. A draft editor can still
        // point to the initial empty tab before the first projection.
        let view = ws.live.last_timeline_rev.map(|rev| rev.0);
        if let Some(vid) = view
            && let Some(client) = cx.try_global::<crate::globals::ProtocolClientGlobal>()
            && let Some(owner) = client.0.tabs.iter().find(|t| {
                // Equal IDs can occur under several agents. A saved chat uses this view
                // only when it is the view's own; otherwise no account is assumed.
                t.view_id == vid
                    && session
                        .as_deref()
                        .is_none_or(|id| t.chat.stored == id || t.chat.id == id)
            })
        {
            let chat = &owner.chat;
            let session_id = [&chat.stored, &chat.id]
                .into_iter()
                .find(|s| !s.is_empty())
                .cloned();
            // The status bar follows this window's projected chat, unlike the
            // session-id-only project cache (which can name another agent).
            let cwd = client
                .0
                .tab_folder(owner)
                .or_else(|| ws.shell.status_bar.cwd.clone());
            return Self {
                generation: ws.live.connection_generation,
                connection: ws.workspace.connection_id.clone(),
                profile: crate::workspace_mutations::norm_profile(&owner.profile).to_owned(),
                chat: id,
                saved: session.is_some(),
                tab,
                view: Some((vid, owner.binding)),
                session_id,
                cwd,
                remote: wings_protocol::remote_owner::is_remote(&owner.profile)
                    || client.0.gateway_url_for(owner).is_none_or(|url| {
                        ws.secondary
                            .upstream()
                            .active_connection()
                            .is_none_or(|a| a.url != url)
                    }),
            };
        }
        let found = otg::resolve_session_terminal_target(ws, &id, cx);
        // A chat owned by another machine has no folder the connected gateway could serve.
        let foreign = view.is_some()
            || otg::is_remote_session(&ws.workspace.sidebar, &id)
            || found
                .profile
                .as_deref()
                .is_some_and(wings_protocol::remote_owner::is_remote);
        let cwd = found.cwd.or_else(|| ws.shell.status_bar.cwd.clone());
        Self {
            generation: ws.live.connection_generation,
            connection: ws.workspace.connection_id.clone(),
            profile: found.profile.unwrap_or_default(),
            chat: id,
            saved: session.is_some(),
            // No binding has this number, so the request goes nowhere.
            view: view.map(|v| (v, u64::MAX)),
            session_id: session,
            remote: foreign,
            tab,
            cwd: cwd.filter(|c| !foreign && !c.trim().is_empty()),
        }
    }

    /// A projected chat is tied to its own socket, including a parked agent. If that
    /// socket disappeared, never substitute the window's currently selected account.
    fn target(&self, ws: &Ws, cx: &App) -> Option<RestTarget> {
        if ws.is_stale_conn(self.generation) {
            return None;
        }
        let mut target = if let Some((view, binding)) = self.view {
            let client = &cx.try_global::<crate::globals::ProtocolClientGlobal>()?.0;
            let tab = client
                .tabs
                .iter()
                .find(|t| t.view_id == view && t.binding == binding)?;
            if crate::workspace_mutations::norm_profile(&tab.profile) != self.profile {
                return None;
            }
            let mut conn = client.rest_account_for_view(Some(view))?;
            let wire = wings_protocol::remote_owner::wire_profile(&self.profile);
            conn.profile = wire.to_owned();
            let http = wings_protocol::http_proxy::HttpProxyClient::new(conn).ok()?;
            RestTarget::new(http, Some(wire), Some(&self.connection), self.generation).ok()?
        } else {
            if otg::is_remote_session(&ws.workspace.sidebar, &self.chat) {
                return None;
            }
            RestTarget::capture(ws, Some(&self.profile), None).ok()??
        };
        target.session_id = self.session_id.clone();
        Some(target)
    }

    /// Whether requests of this scope still go to the machine `target` was made for.
    fn reaches(&self, target: &RestTarget, ws: &Ws, cx: &App) -> bool {
        let url = |t: &RestTarget| t.client.connection().url.clone();
        self.target(ws, cx)
            .is_some_and(|now| url(&now) == url(target))
    }

    /// Cheap check that the window still shows this chat.
    fn still_shown(&self, ws: &Ws) -> bool {
        let session = ws.workspace.active_session_id.as_deref();
        self.generation == ws.live.connection_generation
            && self.connection == ws.workspace.connection_id
            && self.saved == session.is_some()
            && self.tab.as_deref() == ws.shell.active_tab().map(|t| t.id.as_str())
            && session.is_none_or(|s| s == self.chat)
    }

    fn key(&self) -> String {
        format!("{}|{}|{}", self.connection, self.profile, self.chat)
    }
    pub(crate) fn is_chat(&self, stored: &str) -> bool {
        self.saved && self.chat == stored
    }

    /// Identifies a project folder on this scope's machine and profile.
    pub(crate) fn project_key(&self, root: &str) -> String {
        format!("{}|{}|{root}", self.connection, self.profile)
    }

    /// A project read can follow a chat switch, but not a new gateway binding.
    fn same_project_binding(&self, other: &Self) -> bool {
        self.generation == other.generation
            && self.connection == other.connection
            && self.profile == other.profile
            && self.cwd == other.cwd
    }

    fn same_chat(&self, other: &Self) -> bool {
        self.generation == other.generation && self.key() == other.key()
    }

    /// True when `other` is the same projected view after its chat folder arrived on resume.
    pub(super) fn same_delivery_binding(&self, other: &Self) -> bool {
        self.same_chat(other)
            && self.view == other.view
            && self.cwd.is_none()
            && other.cwd.is_some()
    }
}

/// Per-window state of the tool panel.
#[derive(Default)]
pub(crate) struct RightPanelState {
    layout: Layout,
    /// Tool to bring back when the hidden panel is shown again.
    resume: Option<Tool>,
    scope: Option<Scope>,
    saved: persist::Saved,
    loaded: bool,
    save_task: Option<Task<()>>,
    add_menu: Option<gpui::Point<gpui::Pixels>>,
    strip: gpui::ScrollHandle,
    zones: keys::Zones,
    focus: Option<FocusHandle>,
    confirm: Option<confirm::Confirm>,
    /// Web pane shown last frame; a newly opened one comes forward.
    web_mode: RightPaneMode,
    pub(crate) files: files::FilesState,
    /// Files with edits that are not saved, of chats that are not on screen, by project.
    drafts: HashMap<String, files::Draft>,
    pub(crate) review: review::ReviewState,
    artifacts: artifacts::ArtifactsState,
    turns: review::TurnBases,
    terminal: terminal::TerminalState,
    fresh: freshness::Freshness,
    /// A report is being exported.
    exporting: bool,
    /// Held by every running job, so its count tells whether one is still at work.
    jobs: Rc<()>,
}

impl RightPanelState {
    pub(crate) fn front(&self) -> Option<Tool> {
        self.layout.front
    }
    pub(crate) fn tabs(&self) -> &[Tool] {
        &self.layout.tabs
    }
    pub(crate) fn scope(&self) -> Option<&Scope> {
        self.scope.as_ref()
    }
    /// Any floating menu of the tool panel (add-tool, files, export, review, terminal) is open.
    pub(crate) fn has_any_menu(&self) -> bool {
        self.add_menu.is_some()
            || self.files.has_menu()
            || self.review.has_menu()
            || self.artifacts.has_menu()
            || self.terminal.has_menu()
    }
    #[cfg(test)]
    pub(crate) fn open_terminal_menu_for_test(&mut self, pos: gpui::Point<gpui::Pixels>) {
        self.terminal.open_screen_menu_for_test(pos);
    }
    /// Closes every floating menu owned by the tool panel, returning `true` if any closed.
    pub(crate) fn dismiss_menus(&mut self) -> bool {
        self.add_menu.take().is_some()
            | self.files.dismiss_menus()
            | self.review.dismiss_menus()
            | self.artifacts.dismiss_menus()
            | self.terminal.dismiss_menus()
    }
    #[cfg(test)]
    pub(crate) fn open_menu_for_test(
        ws: &mut Ws,
        kind: &str,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Cx<'_>,
    ) {
        match kind {
            "add" => ws.browser_pane.tools.add_menu = Some(position),
            "files" => files::FilesState::open_row_menu_for_test(ws, position, cx),
            "export" => ws.browser_pane.tools.files.open_export_for_test(position),
            "review" => review::ReviewState::open_row_menu_for_test(ws, position, cx),
            "terminal" => ws
                .browser_pane
                .tools
                .terminal
                .open_screen_menu_for_test(position),
            _ => unreachable!("unknown right-panel menu kind: {kind}"),
        }
    }
    /// Whether the panel's shared pane focus handle (Files, Review, Artifacts) is focused.
    pub(crate) fn has_pane_focus(&self, window: &Window) -> bool {
        self.focus.as_ref().is_some_and(|h| h.is_focused(window))
    }
    /// A question of the panel, such as discarding changes, is on screen.
    pub(crate) fn is_asking(&self) -> bool {
        self.confirm.is_some()
    }
    /// Lets the Browser or Screen pane come forward; its tabs stay in the row.
    pub(crate) fn yield_front(&mut self) {
        (self.layout.front, self.resume) = (None, None);
    }
    /// Returns `true` while a tool hides the Browser and Screen panes.
    pub(crate) fn covers_browser(&self) -> bool {
        self.layout.front.is_some()
    }
    pub(crate) fn width(&self) -> f32 {
        clamp_width(self.saved.width.unwrap_or(DEFAULT_WIDTH))
    }
}

pub(crate) fn clamp_width(width: f32) -> f32 {
    if width.is_finite() {
        width.clamp(MIN_RIGHT_PANE_WIDTH, MAX_RIGHT_PANE_WIDTH)
    } else {
        DEFAULT_WIDTH
    }
}

/// Returns the panel state of `ws`.
pub(crate) fn state(ws: &mut Ws) -> &mut RightPanelState {
    &mut ws.browser_pane.tools
}

impl WingsWorkspace {
    /// Answers `terminal.read` from the agent of the chat with runtime id `session`: the text of
    /// that chat's own terminal, or `None` when it has none in this window.
    pub fn read_terminal(
        &mut self,
        session: &str,
        profile: &str,
        params: &Value,
        cx: &App,
    ) -> Option<Value> {
        terminal::read(self, session, profile, params, cx)
    }
}

/// Focus handle shared by the panel's tools; created on first use.
pub(crate) fn focus_handle(ws: &mut Ws, cx: &mut Cx<'_>) -> FocusHandle {
    state(ws)
        .focus
        .get_or_insert_with(|| cx.focus_handle())
        .clone()
}

/// Runs `run` with the window of this workspace once the current update is over.
fn in_window(cx: &mut Cx<'_>, run: impl FnOnce(&mut Ws, &mut Window, &mut Cx<'_>) + 'static) {
    let this = cx.entity_id();
    cx.defer(move |cx| {
        let mut run = Some(run);
        for window in cx.windows() {
            let Some(window) = window.downcast::<Ws>() else {
                continue;
            };
            let _ = window.update(cx, |ws, window, cx| {
                if cx.entity_id() == this
                    && let Some(run) = run.take()
                {
                    run(ws, window, cx);
                }
            });
        }
    });
}

/// Shows `tool`, adding its tab when it is not open yet.
pub(crate) fn open(ws: &mut Ws, tool: Tool, window: &mut Window, cx: &mut Cx<'_>) {
    // A closed panel does not follow all of its chat, and a tab added now would leave with the
    // chat it took this one for.
    follow_scope(ws, cx);
    let panel = state(ws);
    panel.layout.add(tool);
    (panel.layout.front, panel.resume, panel.add_menu) = (Some(tool), None, None);
    panel.zones.use_right();
    let focus = focus_handle(ws, cx);
    window.focus(&focus, cx);
    sync(ws, window, cx);
    if tool == Tool::Terminal {
        terminal::focus_front(ws, window, cx);
    }
    tabs::scroll_to_front(ws);
    remember(ws, cx);
    cx.notify();
}

/// Shows a file attached to the message being written.
pub(crate) fn preview_draft(
    ws: &mut Ws,
    name: String,
    data: &[u8],
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    open(ws, Tool::Files, window, cx);
    files::show_draft(ws, name, data, cx);
}

/// Shows `tool` for the agent. The keyboard stays where it is, so nothing the user is typing
/// lands in a shell.
pub(crate) fn reveal(ws: &mut Ws, tool: Tool, window: &mut Window, cx: &mut Cx<'_>) {
    let before = window.focused(cx);
    open(ws, tool, window, cx);
    if let Some(before) = before {
        window.focus(&before, cx);
    }
}

/// Closes the tab of `tool`; the tab before it comes forward.
pub(crate) fn close(ws: &mut Ws, tool: Tool, window: &mut Window, cx: &mut Cx<'_>) {
    close_tab(ws, tool, true, window, cx);
}

fn close_tab(ws: &mut Ws, tool: Tool, restore: bool, window: &mut Window, cx: &mut Cx<'_>) {
    if tool == Tool::Files && files::edit::is_dirty(ws) {
        return files::edit::leave(ws, files::edit::Leave::Tool, cx);
    }
    let panel = state(ws);
    let Some(at) = panel.layout.tabs.iter().position(|t| *t == tool) else {
        return;
    };
    panel.layout.tabs.remove(at);
    if panel.layout.front == Some(tool) {
        let next = at.min(panel.layout.tabs.len().saturating_sub(1));
        panel.layout.front = panel.layout.tabs.get(next).copied();
    }
    if panel.resume == Some(tool) {
        panel.resume = None;
    }
    match tool {
        Tool::Files => panel.files = files::FilesState::default(),
        // Its shells keep running until they are closed themselves.
        Tool::Terminal => {}
        Tool::Review => panel.review.leave(cx),
        Tool::Artifact => panel.artifacts.clear(),
    }
    if restore {
        ws.restore_root_focus(Some(window), cx);
    }
    remember(ws, cx);
    cx.notify();
}

/// Brings Overview forward, closing the Browser or Screen pane that would cover it.
pub(crate) fn show_overview(ws: &mut Ws, cx: &mut Cx<'_>) {
    state(ws).yield_front();
    bot_screen::rpc::close_browser_pane(ws, cx);
    ws.shell.overview_open = true;
    remember(ws, cx);
    cx.notify();
}

/// Brings the open Browser or Screen pane forward.
pub(crate) fn show_browser(ws: &mut Ws, cx: &mut Cx<'_>) {
    state(ws).yield_front();
    tabs::scroll_to_front(ws);
    remember(ws, cx);
    cx.notify();
}

/// Handles the panel toggle, returning `true` when it hid or restored a tool or web pane.
pub(crate) fn toggle_panel(ws: &mut Ws, cx: &mut Cx<'_>) -> bool {
    let front = state(ws).layout.front;
    if front.is_some() || ws.browser_pane.is_active() {
        bot_screen::rpc::close_browser_pane(ws, cx);
        ws.shell.overview_open = false;
        let panel = state(ws);
        (panel.layout.front, panel.resume) = (None, front);
    } else {
        let Some(tool) = state(ws).resume.take().filter(|_| !ws.shell.overview_open) else {
            return false;
        };
        state(ws).layout.front = Some(tool);
    }
    remember(ws, cx);
    cx.notify();
    true
}

/// Sets the shared panel width; `None` restores the default.
pub(crate) fn resize(ws: &mut Ws, width: Option<f32>, cx: &mut Cx<'_>) {
    state(ws).saved.width = width.map(clamp_width);
    schedule_save(ws, cx);
    cx.notify();
}

fn remember(ws: &mut Ws, cx: &mut Cx<'_>) {
    let panel = state(ws);
    let Some(scope) = panel.scope.as_ref().filter(|s| s.saved) else {
        return;
    };
    let key = scope.key();
    let layout = panel.layout.clone();
    if panel.saved.set_layout(&key, &layout) {
        schedule_save(ws, cx);
    }
}

pub(crate) fn schedule_save(ws: &mut Ws, cx: &mut Cx<'_>) {
    if ws.options.state_preset.is_some() {
        return;
    }
    let Some(path) = persist::default_file() else {
        return;
    };
    state(ws).save_task = Some(cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(SAVE_DELAY).await;
        let saved = weak.update(cx, |ws, _| state(ws).saved.clone()).ok();
        if let Some(saved) = saved {
            cx.background_executor()
                .spawn(async move {
                    let _ = saved.save_to(&path);
                })
                .await;
        }
    }));
}

/// Follows the shown chat: swaps in its tabs and restarts tools whose folder changed.
pub(crate) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    follow_chat(ws, window, cx);
    artifacts::sync(ws, window, cx);
}

fn follow_chat(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if !std::mem::replace(&mut state(ws).loaded, true)
        && ws.options.state_preset.is_none()
        && let Some(path) = persist::default_file()
    {
        state(ws).saved = persist::Saved::load_from(&path);
    }
    review::watch_turns(ws, cx);
    let mode = ws.browser_pane.mode;
    if std::mem::replace(&mut state(ws).web_mode, mode) != mode && mode.is_active() {
        state(ws).yield_front();
        tabs::scroll_to_front(ws);
    }
    if !matches!(state(ws).layout.front, Some(Tool::Files | Tool::Review)) {
        state(ws).fresh.hide();
    }
    review::retire_turn(ws, cx);
    // Runs every frame, so look up the folder only while a tool needs it.
    let settled = ws.browser_pane.tools.scope.as_ref();
    if !ws.browser_pane.tools.covers_browser() && settled.is_some_and(|s| s.still_shown(ws)) {
        return;
    }
    follow_scope(ws, cx);
    review::retire_turn(ws, cx);
    match state(ws).layout.front {
        Some(Tool::Files) => files::sync(ws, window, cx),
        Some(Tool::Terminal) => terminal::sync(ws, window, cx),
        Some(Tool::Review) => review::sync(ws, window, cx),
        Some(Tool::Artifact) | None => {}
    }
}

/// Brings back the tabs of the chat on screen when it is not the one they belong to.
fn follow_scope(ws: &mut Ws, cx: &mut Cx<'_>) {
    let next = Scope::capture(ws, cx);
    let panel = state(ws);
    if panel.scope.as_ref() != Some(&next) {
        let prev = panel.scope.replace(next.clone());
        let first = prev.is_none();
        if !prev.as_ref().is_some_and(|p| p.same_chat(&next)) {
            // A new chat keeps its tabs when its first message gives it a saved identity.
            let left = prev.as_ref().map(Scope::key);
            let was = prev.filter(|p| {
                !p.saved && next.saved && p.tab == next.tab && p.generation == next.generation
            });
            let promoted = was.is_some();
            let was = was.map(|p| p.chat);
            let saved = panel.saved.layout(&next.key()).cloned();
            if saved.is_some() || !(promoted || first) {
                panel.layout = saved.unwrap_or_default();
                panel.resume = None;
                panel.files.forget_draft();
            }
            if !(promoted || first) {
                panel.artifacts.swap(left, &next.key());
            }
            panel.layout.keep_artifacts(!panel.artifacts.is_empty());
            panel.add_menu = None;
            if let Some(was) = was {
                terminal::chat_was_saved(ws, &was, &next.chat);
            }
            remember(ws, cx);
        }
    }
}

/// Runs `job` on a worker thread for the current chat, then hands its result to `done` unless the
/// chat, gateway, or profile changed meanwhile. Returns `false` when no gateway is connected.
pub(crate) fn run_job<T: Send + 'static>(
    ws: &Ws,
    cx: &Cx<'_>,
    job: impl FnOnce(&RestTarget) -> T + Send + 'static,
    done: impl FnOnce(&mut Ws, T, &mut Cx<'_>) + 'static,
) -> bool {
    run_owned_job(ws, cx, Scope::eq, job, done)
}

/// Tree and review reads belong to the project, not the tab displaying it.
fn run_project_job<T: Send + 'static>(
    ws: &Ws,
    cx: &Cx<'_>,
    job: impl FnOnce(&RestTarget) -> T + Send + 'static,
    done: impl FnOnce(&mut Ws, T, &mut Cx<'_>) + 'static,
) -> bool {
    run_owned_job(ws, cx, Scope::same_project_binding, job, done)
}

fn run_owned_job<T: Send + 'static>(
    ws: &Ws,
    cx: &Cx<'_>,
    owns: fn(&Scope, &Scope) -> bool,
    job: impl FnOnce(&RestTarget) -> T + Send + 'static,
    done: impl FnOnce(&mut Ws, T, &mut Cx<'_>) + 'static,
) -> bool {
    let Some(scope) = ws.browser_pane.tools.scope.clone() else {
        return false;
    };
    let Some(target) = scope.target(ws, cx) else {
        return false;
    };
    let Ok(reply) = target.clone().spawn_blocking("wings-tool-panel", job) else {
        return false;
    };
    let running = Rc::clone(&ws.browser_pane.tools.jobs);
    cx.spawn(async move |weak, cx| {
        let _running = running;
        let Ok(out) = reply.recv().await else { return };
        let _ = weak.update(cx, |ws, cx| {
            if ws
                .browser_pane
                .tools
                .scope()
                .is_some_and(|now| owns(&scope, now))
                && owns(&scope, &Scope::capture(ws, cx))
                && scope.reaches(&target, ws, cx)
            {
                done(ws, out, cx);
                cx.notify();
            }
        });
    })
    .detach();
    true
}

/// Reports a failed action.
pub(crate) fn warn(ws: &mut Ws, title: &'static str, detail: Option<&str>, cx: &mut Cx<'_>) {
    let detail = detail.and_then(|d| ws.sanitize_toast_err(d, cx));
    ws.push_toast(title, detail, ToastTone::Warning);
    cx.notify();
}

/// Returns `true` when the workspace folder is on this computer.
pub(crate) fn is_local(ws: &Ws) -> bool {
    otg::is_local_connection(ws)
        && !(ws.browser_pane.tools.covers_browser()
            && ws
                .browser_pane
                .tools
                .scope()
                .is_some_and(|s| s.still_shown(ws) && s.remote))
}

#[cfg(test)]
mod flip_tests;
#[cfg(test)]
mod overview_item_tests;
#[cfg(test)]
mod owner_tests;
#[cfg(test)]
mod test_gateway;
#[cfg(test)]
pub(crate) mod test_host;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod traffic_tests;
