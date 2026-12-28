//! Live subagent polling, composer status-stack projection, transcript wait-row
//! projection, and steer/interrupt action routing for [`WingsWorkspace`].

use std::collections::HashSet;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{BorrowAppContext, Context, Window};
use wings_composer::model::ComposerAction;
use wings_composer::{SubagentAction, SubagentStackState};
use wings_protocol::core::model_label::context_pick_base;
use wings_protocol::core::subagents::{SubagentControlKind, SubagentControlStatus};
use wings_protocol::core::tool_title::tool_present_verb;
use wings_protocol::core::wake::WakeSignal;
use wings_protocol::core::{Client, Phase, Tab};
use wings_transcript::wait_status::display_model_name;
use wings_transcript::{WaitPhaseKind, WaitRowModel};

#[path = "wait_phase.rs"]
mod wait_phase;
use crate::globals::ProtocolClientGlobal;
use crate::live_project_rows::active_model_for;
use crate::status_stack_glue::sync_client_status_stack;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use wait_phase::{QuietClock, infer_wait_phase, is_thinking};
#[path = "subagent_poll_sync.rs"]
mod poll_sync;
#[path = "quiet_wait.rs"]
mod quiet_wait;

/// Interval for polling `subagent.list` while the active pane is visible and
/// has live or roster-seeded subagents.
pub(crate) const SUBAGENT_LIST_POLL: Duration = Duration::from_secs(5);

/// Interval for polling `subagent.tail` while a live subagent row is selected
/// and visible in the expanded status stack.
pub(crate) const SUBAGENT_TAIL_POLL: Duration = Duration::from_secs(2);

/// Delay before revealing a tool-drafting verb in the wait row so fast tool
/// argument streams do not strobe labels.
pub(crate) const DRAFTING_REVEAL_DELAY: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, PartialEq, Eq)]
struct SubagentTabKey {
    view_id: u64,
    binding: u64,
    session_id: String,
}

/// Per-window polling timestamps and tab-identity state for subagents and the
/// transcript wait row, owned by [`crate::live_client::LiveState`].
#[derive(Debug, Default)]
pub(crate) struct SubagentPollState {
    /// Checks that only repair a missed event run less often.
    on_battery: bool,
    /// Since when the active turn has shown nothing new.
    quiet: QuietClock,
    /// Tool row whose copy waits for its whole output.
    pub(crate) copy_when_loaded: Option<String>,
    pub(super) last_roster_poll: Option<Instant>,
    pub(super) last_list_poll: Option<Instant>,
    last_hydrated_tab: Option<SubagentTabKey>,
    active_tab: Option<SubagentTabKey>,
    pub(super) tail_poll: Option<(String, Instant)>,
    pending_steer_ids: HashSet<String>,
    hidden_thinking_since: Option<(u64, Instant)>,
    reset_pending: bool,
    observer_installed: bool,
    window_was_active: bool,
    pub(super) wait_redraw_deferred: bool,
    pub(crate) queue_expanded_by_view: std::collections::HashMap<u64, bool>,
    pub(crate) last_queue_view: Option<u64>,
}

impl SubagentPollState {
    /// Returns a cleared offline state preserving installed window-observer flags
    /// and marking the next `sync_tab_subagents` call to clear `composer.subagents`.
    pub(crate) fn for_offline(&self) -> Self {
        Self {
            reset_pending: true,
            observer_installed: self.observer_installed,
            window_was_active: self.window_was_active,
            ..Self::default()
        }
    }

    /// Clears transient poll timestamps and per-tab tracking after disconnecting.
    pub(crate) fn on_disconnect(&mut self) {
        *self = self.for_offline();
    }

    /// Clears active-tab projection bookkeeping when no online tab is displayed.
    pub(crate) fn clear_active(&mut self) {
        self.active_tab = None;
        self.pending_steer_ids.clear();
        self.tail_poll = None;
        self.hidden_thinking_since = None;
        self.last_queue_view = None;
        self.wait_redraw_deferred = false;
    }

    /// Clears transient visibility-scoped hydration and tail timestamps.
    fn clear_hidden(&mut self) {
        self.last_hydrated_tab = None;
        self.tail_poll = None;
    }
}

/// Returns the current Unix epoch timestamp in milliseconds (`0` on clock error).
pub(crate) fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn tab_session_key(tab: &Tab) -> &str {
    if !tab.chat.stored.is_empty() {
        tab.chat.stored.as_str()
    } else {
        tab.chat.id.as_str()
    }
}

fn tab_identity(tab: &Tab) -> SubagentTabKey {
    SubagentTabKey {
        view_id: tab.view_id,
        binding: tab.binding,
        session_id: tab_session_key(tab).to_owned(),
    }
}

fn hydrate_key(client: &Client) -> Option<SubagentTabKey> {
    let tab = client.tabs.get(client.selected)?;
    if client.phase_for(tab) != Phase::Online || tab.chat.id.is_empty() {
        return None;
    }
    Some(SubagentTabKey {
        view_id: tab.view_id,
        binding: tab.binding,
        session_id: tab.chat.id.clone(),
    })
}

fn active_online_view_id(client: &Client) -> Option<u64> {
    let tab = client.tabs.get(client.selected)?;
    (client.phase_for(tab) == Phase::Online && !tab.chat.id.is_empty()).then_some(tab.view_id)
}

fn owned_online_tab_view_id(client: &Client, subagent_id: Option<&str>) -> Option<u64> {
    let tab = client.tabs.get(client.selected)?;
    if client.phase_for(tab) != Phase::Online
        || tab.chat.id.is_empty()
        || client.opening_tab(tab.view_id)
        || tab.retry
    {
        return None;
    }
    if let Some(raw_id) = subagent_id {
        let id = raw_id.trim();
        let owns_live = !id.is_empty()
            && tab
                .chat
                .subagents
                .iter()
                .any(|s| s.id == id && s.status.is_live());
        if !owns_live {
            return None;
        }
    }
    Some(tab.view_id)
}

fn active_tab_has_subagents(client: &Client) -> bool {
    let Some(tab) = client.tabs.get(client.selected) else {
        return false;
    };
    tab.chat.subagents.iter().any(|s| s.status.is_live())
        || client
            .roster_entry_for_tab(tab)
            .is_some_and(|entry| entry.subagents > 0)
}

fn active_tab_has_live_subagent(client: &Client, id: &str) -> bool {
    client.tabs.get(client.selected).is_some_and(|tab| {
        tab.chat
            .subagents
            .iter()
            .any(|s| s.id == id && s.status.is_live())
    })
}

fn refresh_rosters(client: &mut Client, polls: &mut SubagentPollState, now: Instant) {
    if client.phase != Phase::Online && !client.root_online() {
        return;
    }
    let mut profiles = Vec::new();
    client.socket_profiles(&mut profiles);
    if !profiles.is_empty() {
        client.refresh_live_work_rosters(&profiles, now);
    }
    polls.last_roster_poll = Some(now);
}

fn roster_due(client: &Client, polls: &SubagentPollState, now: Instant) -> bool {
    let gap = poll_sync::roster_interval(client, polls.on_battery);
    polls
        .last_roster_poll
        .is_none_or(|prev| now.saturating_duration_since(prev) >= gap)
}

/// Installs window activation (focus) and visibility observers once per window
/// so regaining focus refreshes rosters and retries `subagent.list`, and hiding
/// clears visibility-scoped hydration state.
pub(crate) fn ensure_window_observer(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if ws.live.subagent_polls.observer_installed {
        return;
    }
    ws.live.subagent_polls.observer_installed = true;
    ws.live.subagent_polls.window_was_active = window.is_window_active();
    cx.observe_window_activation(window, |this, window, cx| {
        let active = window.is_window_active();
        let changed = active != this.live.subagent_polls.window_was_active;
        let focused = active && changed;
        this.live.subagent_polls.window_was_active = active;
        if focused {
            on_window_focus_at(this, Instant::now(), cx);
            crate::workspace_actions::session_actions::connection_notice_glue::handle_window_wake(
                this,
                WakeSignal::WindowFocus,
                window,
                cx,
            );
        }
        if changed {
            if !active {
                crate::live_project::subagent_sidebar_sync::dismiss_all_hovers(this, cx);
            }
            crate::live_client::helpers::presence_glue::on_window_state(this, window, cx);
        }
    })
    .detach();
    cx.observe_window_visibility(window, |this, visibility, window, cx| {
        let visible = visibility.is_visible();
        if !visible {
            crate::live_project::subagent_sidebar_sync::dismiss_all_hovers(this, cx);
        }
        poll_sync::handle_visibility_transition(this, visible, window, cx);
        if visible {
            crate::workspace_actions::session_actions::connection_notice_glue::handle_window_wake(
                this,
                WakeSignal::Visibility,
                window,
                cx,
            );
            quiet_wait::flush_deferred(this, cx);
        } else {
            this.live.subagent_polls.clear_hidden();
        }
        crate::live_client::helpers::presence_glue::on_window_state_with(
            this,
            visible,
            window.is_window_active(),
            window,
            cx,
        );
    })
    .detach();
}

/// Refreshes all socket-profile rosters and performs a one-shot `subagent.list`
/// hydration for the active online tab when visible.
pub(crate) fn on_client_connected(
    client: &mut Client,
    polls: &mut SubagentPollState,
    pane_visible: bool,
    now: Instant,
) {
    polls.last_hydrated_tab = None;
    polls.last_list_poll = None;
    polls.tail_poll = None;
    refresh_rosters(client, polls, now);
    sync_client_hydration(client, polls, pane_visible, now);
}

/// Workspace hook invoked when the live client transitions into `Phase::Online`.
pub(crate) fn on_connected(
    ws: &mut WingsWorkspace,
    window: &Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !ws.is_live_mode() || !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    let pane_visible = window.is_visible() && ws.shell.active_nav.is_native();
    let now = Instant::now();
    let first = crate::live_client::sync::note_shared_connected(ws, now, cx);
    let polls = &mut ws.live.subagent_polls;
    cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        if first {
            on_client_connected(&mut g.0, polls, pane_visible, now);
        } else {
            polls.last_roster_poll = Some(now);
            sync_client_hydration(&mut g.0, polls, pane_visible, now);
        }
    });
}

/// Issues a one-shot `subagent.list` on tab open/switch/reveal and immediately
/// drains `tab.runstate_dirty` on the active visible online tab.
pub(crate) fn sync_client_hydration(
    client: &mut Client,
    polls: &mut SubagentPollState,
    pane_visible: bool,
    now: Instant,
) {
    if !pane_visible {
        polls.clear_hidden();
        return;
    }
    let Some(view_id) = active_online_view_id(client) else {
        polls.last_list_poll = None;
        polls.clear_hidden();
        return;
    };
    let key = hydrate_key(client);
    if key != polls.last_hydrated_tab {
        if !client.mail.pushes || active_tab_has_subagents(client) {
            client.refresh_subagents(view_id);
        }
        polls.last_hydrated_tab = key;
        polls.last_list_poll = Some(now);
        polls.tail_poll = None;
    }
    if client.ask_delegation_outcomes(view_id) || client.refresh_subagents_if_dirty(view_id) {
        polls.last_list_poll = Some(now);
    }
}

/// Workspace hook invoked after `sync_from_client` while `Phase::Online`.
pub(crate) fn on_sync(ws: &mut WingsWorkspace, window: &Window, cx: &mut Context<WingsWorkspace>) {
    if !ws.is_live_mode() || !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    let pane_visible = window.is_visible() && ws.shell.active_nav.is_native();
    let now = Instant::now();
    let polls = &mut ws.live.subagent_polls;
    cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        sync_client_hydration(&mut g.0, polls, pane_visible, now);
    });
}

/// Focus is not a reason to download again (`RELOAD-RULES.md` Rule 5); this hook
/// intentionally emits zero RPCs. Reconnect wake and hidden-return revalidation
/// remain handled by `handle_window_wake` and `observe_window_visibility`.
#[cfg(test)]
pub(crate) fn on_client_focus(_: &mut Client, _: &mut SubagentPollState, _: bool, _: Instant) {}

/// Workspace focus hook — intentionally issues no reads (`RELOAD-RULES.md` Rule 5).
pub(crate) fn on_window_focus_at(
    _: &mut WingsWorkspace,
    _: Instant,
    _: &mut Context<WingsWorkspace>,
) {
}

/// Advances periodic `10 s` roster, `5 s` subagent-list, and `2 s`
/// subagent-tail polls plus immediate `runstate_dirty` draining at `now`.
pub(crate) fn tick_client_polls(
    client: &mut Client,
    polls: &mut SubagentPollState,
    window_visible: bool,
    pane_visible: bool,
    selected_tail_id: Option<&str>,
    now: Instant,
) {
    if window_visible && roster_due(client, polls, now) {
        refresh_rosters(client, polls, now);
    }
    sync_client_hydration(client, polls, pane_visible, now);
    if !pane_visible {
        return;
    }
    let Some(view_id) = active_online_view_id(client) else {
        return;
    };
    let list_gap = poll_sync::list_interval(client, polls.on_battery);
    if active_tab_has_subagents(client) {
        match polls.last_list_poll {
            None => polls.last_list_poll = Some(now),
            Some(prev) if now.saturating_duration_since(prev) >= list_gap => {
                client.refresh_subagents(view_id);
                polls.last_list_poll = Some(now);
            }
            Some(_) => {}
        }
    } else {
        polls.last_list_poll = None;
    }
    let tail_gap = poll_sync::tail_interval(client);
    match selected_tail_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) if active_tab_has_live_subagent(client, id) => {
            let due = polls.tail_poll.as_ref().is_none_or(|(cur, prev)| {
                cur != id || now.saturating_duration_since(*prev) >= tail_gap
            });
            if due {
                client.refresh_subagent_tail(view_id, id);
                polls.tail_poll = Some((id.to_owned(), now));
            }
        }
        _ => polls.tail_poll = None,
    }
}

/// Runs one housekeeping polling tick using explicit clock and visibility inputs.
/// Returns `true` when visible wait-row or subagent elapsed state changed.
#[cfg(test)]
pub(crate) fn tick_polls_at(
    ws: &mut WingsWorkspace,
    window_visible: bool,
    now: Instant,
    now_ms: i64,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    tick_polls_with(ws, window_visible, false, now, now_ms, cx)
}

fn tick_polls_with(
    ws: &mut WingsWorkspace,
    window_visible: bool,
    a11y: bool,
    now: Instant,
    now_ms: i64,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if !ws.is_live_mode()
        || ws.live.last_phase != Some(Phase::Online)
        || !cx.has_global::<ProtocolClientGlobal>()
    {
        return false;
    }
    let pane_visible = window_visible && ws.shell.active_nav.is_native();
    let tail_visible = pane_visible
        && ws.workspace.composer.status_drawer_open
        && ws.workspace.composer.subagents.expanded;
    let selected_id = tail_visible
        .then(|| ws.workspace.composer.subagents.selected_id.clone())
        .flatten();
    let active_view = active_online_view_id(&cx.global::<ProtocolClientGlobal>().0);
    poll_sync::pull_shared_timestamps(ws, active_view, selected_id.as_deref(), cx);
    let vis = quiet_wait::snapshot(ws, pane_visible, a11y);
    let polls = &mut ws.live.subagent_polls;
    polls.on_battery = crate::system_power::battery_in_use(cx);
    let wait = &mut ws.workspace.transcript.wait;
    let transcript_busy = ws.workspace.transcript.busy;
    let subagents = &mut ws.workspace.composer.subagents;
    let changed = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        let client = &mut g.0;
        let sel = selected_id.as_deref();
        tick_client_polls(client, polls, window_visible, pane_visible, sel, now);
        let mut changed = false;
        if let Some(tab) = client.tabs.get(client.selected)
            && (transcript_busy || tab.chat.busy || tab.chat.compacting())
        {
            let mut next = WaitRowModel::default();
            project_wait_row_at(client, tab, polls, &mut next, now);
            if *wait != next {
                changed |= quiet_wait::needs_redraw(wait, &next, vis, polls);
                *wait = next;
            }
        }
        if subagents.has_items() && subagents.now_ms != now_ms {
            subagents.now_ms = now_ms;
            changed |= tail_visible;
        }
        changed
    });
    poll_sync::push_shared_timestamps(ws, active_view, cx);
    changed
}

/// Workspace hook invoked from `poll_live_housekeeping`.
pub(crate) fn tick_polls(ws: &mut WingsWorkspace, w: &Window, cx: &mut Context<WingsWorkspace>) {
    let (vis, a11y, now, ms) = (
        w.is_visible(),
        w.is_a11y_active(),
        Instant::now(),
        current_epoch_ms(),
    );
    if tick_polls_with(ws, vis, a11y, now, ms, cx) {
        crate::workspace::cached_panes::redraw_chat(ws, cx);
    }
}

/// Copies `tab`'s live subagents, roster seed, control feedback, and transcript
/// tails into `out`, preserving `expanded`, `selected_id`, and `drafts` while
/// staying on the same tab/session identity and clearing them on tab switch or
/// after an offline/disconnect transition.
pub(crate) fn sync_tab_subagents(
    client: &Client,
    tab: &Tab,
    polls: &mut SubagentPollState,
    out: &mut SubagentStackState,
    now_ms: i64,
) {
    let key = tab_identity(tab);
    if std::mem::take(&mut polls.reset_pending)
        || polls.active_tab.as_ref().is_some_and(|prev| prev != &key)
    {
        *out = SubagentStackState::default();
        polls.pending_steer_ids.clear();
        polls.tail_poll = None;
    }
    polls.active_tab = Some(key);

    if out.live != tab.chat.subagents {
        out.live = tab.chat.subagents.clone();
    }
    let (seed_count, seed_tasks) = match client.roster_entry_for_tab(tab) {
        Some(entry) => (entry.subagents, entry.tasks),
        None => (0, Vec::new()),
    };
    out.seed_count = seed_count;
    if out.seed_tasks != seed_tasks {
        out.seed_tasks = seed_tasks;
    }
    let controls = &tab.chat.subagent_controls;
    if out.feedback != controls.feedback {
        out.feedback = controls.feedback.clone();
    }
    if out.tails != controls.tails {
        out.tails = controls.tails.clone();
    }
    if out.tail_errors != controls.tail_errors {
        out.tail_errors = controls.tail_errors.clone();
    }
    if out.details != controls.details {
        out.details = controls.details.clone();
    }
    polls.pending_steer_ids.retain(|id| {
        let Some(entry) = controls.feedback.get(id) else {
            return false;
        };
        if entry.kind != SubagentControlKind::Steer {
            return false;
        }
        if entry.pending {
            return true;
        }
        if entry.status == SubagentControlStatus::Queued {
            out.drafts.remove(id);
        }
        false
    });
    out.has_runtime = client.phase_for(tab) == Phase::Online && !tab.chat.id.is_empty();
    out.now_ms = if out.has_items() { now_ms } else { 0 };
}

/// Populates `out` from `tab.chat` and the active model display name at `now`.
pub(crate) fn project_wait_row_at(
    client: &Client,
    tab: &Tab,
    polls: &mut SubagentPollState,
    out: &mut WaitRowModel,
    now: Instant,
) {
    let tab_on = client.phase_for(tab) == Phase::Online;
    let provider_wait = tab_on
        .then(|| tab.chat.provider_wait.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let compacting = tab.chat.compacting();
    if !tab.chat.busy && !compacting && provider_wait.is_none() {
        polls.hidden_thinking_since = None;
        let running = tab.chat.subagents.iter().filter(|s| s.status.is_live());
        *out = WaitRowModel {
            resume_count: running.count(),
            ..WaitRowModel::default()
        };
        return;
    }
    let raw_model = active_model_for(client, Some(tab)).model.trim();
    let model_display = (!raw_model.is_empty())
        .then(|| display_model_name(context_pick_base(raw_model).unwrap_or(raw_model)))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let drafting_verb = tab.chat.drafting_tool().and_then(|(name, since)| {
        (now.saturating_duration_since(since) >= DRAFTING_REVEAL_DELAY)
            .then(|| tool_present_verb(name).to_owned())
    });
    let kind = infer_wait_phase(&tab.chat, client.show_reasoning);
    polls.quiet.observe(tab, now, client.show_reasoning);
    let quiet = polls.quiet.quiet_since(now);
    let started = tab.chat.turn_started();
    let named = compacting || provider_wait.is_some() || drafting_verb.is_some();
    // The turn's own age only times a wait for its first word or a summary of the thread;
    // any later wait is timed from the last visible progress (status.tsx:475-482).
    let wordless = matches!(kind, WaitPhaseKind::Ttft | WaitPhaseKind::HiddenThinking);
    let since = if compacting || wordless {
        started
    } else {
        let drafting = tab.chat.drafting_tool().map(|(_, since)| since);
        quiet.or(drafting).or(started)
    };
    let elapsed_s = since.map_or(0, |at| now.saturating_duration_since(at).as_secs());
    let asking = !tab.chat.questions.is_empty();
    let settling = !wordless && (asking || (!named && quiet.is_none()));
    let stalled = !wordless && !settling;
    let thinking_elapsed_s = if is_thinking(&tab.chat) {
        let since = match polls.hidden_thinking_since {
            Some((vid, t)) if vid == tab.view_id => t,
            _ => {
                polls.hidden_thinking_since = Some((tab.view_id, now));
                now
            }
        };
        now.saturating_duration_since(since).as_secs()
    } else {
        polls.hidden_thinking_since = None;
        0
    };
    *out = WaitRowModel {
        model_display,
        elapsed_s,
        thinking_elapsed_s,
        kind,
        compacting,
        drafting_verb,
        provider_wait,
        settling,
        stalled,
        resume_count: 0,
    };
}

/// Populates `out` from `tab.chat` using the current monotonic instant.
pub(crate) fn project_wait_row(
    client: &Client,
    tab: &Tab,
    polls: &mut SubagentPollState,
    out: &mut WaitRowModel,
) {
    project_wait_row_at(client, tab, polls, out, Instant::now());
}

/// Routes a [`SubagentAction`] emitted by the composer status stack.
///
/// `Steer` and `Interrupt` fail closed unless the workspace is live and
/// connected and the active tab is online and owns the target live subagent.
pub(crate) fn handle(
    ws: &mut WingsWorkspace,
    action: SubagentAction,
    cx: &mut Context<WingsWorkspace>,
) {
    handle_at(ws, action, Instant::now(), current_epoch_ms(), cx);
}

pub(crate) fn handle_at(
    ws: &mut WingsWorkspace,
    action: SubagentAction,
    now: Instant,
    now_ms: i64,
    cx: &mut Context<WingsWorkspace>,
) {
    let connected = ws.is_live_mode()
        && ws.connection_mode == ConnectionMode::Connected
        && cx.has_global::<ProtocolClientGlobal>();
    match action {
        SubagentAction::ToggleSection => {
            if !ws
                .workspace
                .composer
                .apply_action(ComposerAction::Subagent(SubagentAction::ToggleSection))
            {
                return;
            }
            if ws.is_live_mode() && cx.has_global::<ProtocolClientGlobal>() {
                let (composer, polls) = (&mut ws.workspace.composer, &mut ws.live.subagent_polls);
                cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                    let client = &mut g.0;
                    sync_client_status_stack(client, polls, composer, now_ms);
                    if composer.subagents.expanded {
                        if connected && let Some(view_id) = active_online_view_id(client) {
                            client.refresh_subagents(view_id);
                            polls.last_list_poll = Some(now);
                            if let Some(id) = composer.subagents.selected_id.clone()
                                && active_tab_has_live_subagent(client, &id)
                            {
                                client.refresh_subagent_tail(view_id, &id);
                                polls.tail_poll = Some((id, now));
                            }
                        }
                    } else {
                        polls.tail_poll = None;
                    }
                });
            }
            cx.notify();
        }
        SubagentAction::Select(next) => {
            if !ws.workspace.composer.apply_action(ComposerAction::Subagent(
                SubagentAction::Select(next.clone()),
            )) {
                return;
            }
            match next {
                None => ws.live.subagent_polls.tail_poll = None,
                Some(id) if connected => {
                    let (composer, polls) =
                        (&mut ws.workspace.composer, &mut ws.live.subagent_polls);
                    cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                        let client = &mut g.0;
                        if let Some(view_id) = owned_online_tab_view_id(client, Some(&id)) {
                            client.refresh_subagent_tail(view_id, &id);
                            polls.tail_poll = Some((id, now));
                            sync_client_status_stack(client, polls, composer, now_ms);
                        } else {
                            polls.tail_poll = None;
                        }
                    });
                }
                Some(_) => ws.live.subagent_polls.tail_poll = None,
            }
            cx.notify();
        }
        SubagentAction::SetDraft(id, text) => {
            if ws
                .workspace
                .composer
                .apply_action(ComposerAction::Subagent(SubagentAction::SetDraft(id, text)))
            {
                cx.notify();
            }
        }
        SubagentAction::Steer(id) if connected => {
            let draft = ws
                .workspace
                .composer
                .subagents
                .drafts
                .get(&id)
                .cloned()
                .unwrap_or_default();
            if draft.trim().is_empty() {
                return;
            }
            let (composer, polls) = (&mut ws.workspace.composer, &mut ws.live.subagent_polls);
            let sent = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                let client = &mut g.0;
                let Some(view_id) = owned_online_tab_view_id(client, Some(&id)) else {
                    return false;
                };
                if client.steer_subagent(view_id, &id, &draft) {
                    polls.pending_steer_ids.insert(id.clone());
                    sync_client_status_stack(client, polls, composer, now_ms);
                    true
                } else {
                    false
                }
            });
            if sent {
                cx.notify();
            }
        }
        SubagentAction::Interrupt(id) if connected => {
            let (composer, polls) = (&mut ws.workspace.composer, &mut ws.live.subagent_polls);
            let sent = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                let client = &mut g.0;
                let Some(view_id) = owned_online_tab_view_id(client, Some(&id)) else {
                    return false;
                };
                if client.interrupt_subagent(view_id, &id) {
                    sync_client_status_stack(client, polls, composer, now_ms);
                    true
                } else {
                    false
                }
            });
            if sent {
                cx.notify();
            }
        }
        SubagentAction::Steer(_) | SubagentAction::Interrupt(_) => {}
    }
}

#[cfg(test)]
#[path = "subagent_restore_tests.rs"]
mod restore_tests;

#[cfg(test)]
#[path = "turn_clock_tests.rs"]
mod turn_clock_tests;
