//! Lifecycle synchronization for per-chat `process.list` background tasks.
//!
//! Fetches `process.list` for the displayed live chat on:
//! - initial open, tab switch/return, or navigation back to native chats;
//! - gateway connect/reconnect and same-id session rebind (`Tab::binding`);
//! - window focus and window visibility becoming visible;
//! - reactive `process_refresh_needed` marks or a new `subagent.roster` snapshot
//!   reporting background work the list does not currently contain;
//! - a 5-second safety-net poll only while a running (non-placeholder) row is
//!   tracked and the pane is visible, to notice silent exits.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Context, Global, Subscription, Task, Window};
use wings_composer::model::ComposerState;
use wings_protocol::core::status_stack::{
    BackgroundProcess, BackgroundState, PendingBackground, StatusStack,
};
use wings_protocol::core::{Client, Phase};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::displayed_tab;
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace::draft_store::displayed_view_id;

/// Safety-net poll cadence while a visible chat tracks a running background row.
pub(crate) const BACKGROUND_POLL_INTERVAL: Duration = Duration::from_secs(5);
const MAX_SHARED_POLL_ENTRIES: usize = 128;

type SyncKey = (u64, u64, String);
type ChatKey = (u64, String, String);

/// Per-window background-process sync state stored inside [`crate::status_card::StatusCard`].
#[derive(Default)]
pub(crate) struct State {
    observer_installed: bool,
    window_was_active: bool,
    _subs: Vec<Subscription>,
    last_chat: Option<ChatKey>,
    last_had_bg: bool,
    last_synced: Option<SyncKey>,
    last_roster_rev: u64,
    dismiss_task: Option<(Instant, Task<()>)>,
}

impl State {
    fn clear(&mut self) {
        self.last_synced = None;
        self.last_roster_rev = 0;
    }
}

fn same_chat(a: &ChatKey, b: &ChatKey) -> bool {
    if a.0 != b.0 {
        return false;
    }
    if !a.1.is_empty() && !b.1.is_empty() {
        return a.1 == b.1;
    }
    if !a.2.is_empty() && !b.2.is_empty() {
        return a.2 == b.2;
    }
    a.1.is_empty() && b.1.is_empty() && a.2.is_empty() && b.2.is_empty()
}

fn window_tab<'a>(ws: &Ws, client: &'a Client) -> Option<&'a wings_protocol::core::Tab> {
    if ws.live.multi_window_pinned {
        let vid = displayed_view_id(ws).or_else(|| ws.live.last_timeline_rev.map(|(v, _, _)| v));
        return displayed_tab(client, vid);
    }
    client.tabs.get(client.selected)
}

fn track_chat_visit(ws: &mut Ws, client: &Client) {
    let next = window_tab(ws, client)
        .map(|tab| (tab.view_id, tab.chat.stored.clone(), tab.chat.id.clone()));
    if let (Some(prev), Some(curr)) = (&ws.status_card.bg_sync.last_chat, &next)
        && !same_chat(prev, curr)
    {
        ws.workspace.composer.status_ui.tasks_open = false;
        ws.workspace.composer.status_stack_expanded = false;
    }
    ws.status_card.bg_sync.last_chat = next;
}

/// App-wide poll timestamps keyed by `(view_id, binding)` so two windows
/// displaying the same tab share one 5-second poll cadence.
#[derive(Default)]
struct SharedBgPoll {
    last_poll: HashMap<(u64, u64), Instant>,
}

impl Global for SharedBgPoll {}

impl SharedBgPoll {
    fn record(&mut self, key: (u64, u64), now: Instant) {
        if !self.last_poll.contains_key(&key) && self.last_poll.len() >= MAX_SHARED_POLL_ENTRIES {
            let cutoff = now
                .checked_sub(BACKGROUND_POLL_INTERVAL.saturating_mul(2))
                .unwrap_or(now);
            self.last_poll.retain(|_, &mut ts| ts >= cutoff);
            if self.last_poll.len() >= MAX_SHARED_POLL_ENTRIES
                && let Some(oldest) = self
                    .last_poll
                    .iter()
                    .min_by_key(|(_, ts)| **ts)
                    .map(|(k, _)| *k)
            {
                self.last_poll.remove(&oldest);
            }
        }
        self.last_poll.insert(key, now);
    }

    fn clear(&mut self) {
        self.last_poll.clear();
    }
}

struct Target {
    view_id: u64,
    binding: u64,
    session_id: String,
    has_running: bool,
    dirty: bool,
    roster_bg: usize,
    roster_rev: u64,
}

fn pane_visible(ws: &Ws, window_visible: bool) -> bool {
    window_visible && ws.shell.active_nav.is_native()
}

fn displayed_target(ws: &Ws, client: &Client) -> Option<Target> {
    let tab = window_tab(ws, client)?;
    if client.phase_for(tab) != Phase::Online
        || tab.chat.id.is_empty()
        || client.opening_tab(tab.view_id)
        || tab.retry
    {
        return None;
    }
    let stack = &tab.chat.status_stack;
    let has_running = stack.background.iter().any(|p| {
        p.state == BackgroundState::Running && !stack.dismissed_background.contains(&p.id)
    });
    let roster_bg = client
        .roster_entry_for_tab(tab)
        .map_or(0, |entry| entry.background);
    let roster_rev = client.roster_revision_for_tab(tab);
    Some(Target {
        view_id: tab.view_id,
        binding: tab.binding,
        session_id: tab.chat.id.clone(),
        has_running,
        dirty: tab.chat.process_refresh_needed,
        roster_bg,
        roster_rev,
    })
}

fn ensure_shared(cx: &mut App) {
    if !cx.has_global::<SharedBgPoll>() {
        cx.set_global(SharedBgPoll::default());
    }
}

fn record_poll(key: (u64, u64), now: Instant, cx: &mut Context<Ws>) {
    ensure_shared(cx);
    cx.update_global::<SharedBgPoll, _>(|shared, _| shared.record(key, now));
}

fn send_refresh(view_id: u64, binding: u64, now: Instant, cx: &mut Context<Ws>) -> bool {
    let sent = cx.update_global::<Pcg, _>(|g, _| g.0.try_refresh_background_processes(view_id));
    if sent {
        record_poll((view_id, binding), now, cx);
    }
    sent
}

/// Installs per-window activation and visibility observers once per workspace window.
pub(crate) fn ensure_window_observer(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    if ws.status_card.bg_sync.observer_installed {
        return;
    }
    ws.status_card.bg_sync.observer_installed = true;
    ws.status_card.bg_sync.window_was_active = window.is_window_active();
    let act_sub = cx.observe_window_activation(window, |this, window, cx| {
        let active = window.is_window_active();
        let focused = active && !this.status_card.bg_sync.window_was_active;
        this.status_card.bg_sync.window_was_active = active;
        if focused {
            let now = cx.background_executor().now();
            let seen = crate::hud::seen(this, window, cx);
            on_focus_at(this, seen, now, cx);
        }
    });
    let vis_sub = cx.observe_window_visibility(window, |this, visibility, window, cx| {
        let visible = crate::hud::seen_when(this, visibility.is_visible(), cx);
        if visible {
            let now = cx.background_executor().now();
            on_sync_at(this, true, now, cx);
            schedule_auto_dismiss(this, window, now, cx);
        } else {
            this.status_card.bg_sync.clear();
        }
    });
    ws.status_card.bg_sync._subs.push(act_sub);
    ws.status_card.bg_sync._subs.push(vis_sub);
}

fn reproject_displayed(ws: &mut Ws, cx: &mut Context<Ws>) {
    let pinned = ws
        .live
        .multi_window_pinned
        .then(|| displayed_view_id(ws).or_else(|| ws.live.last_timeline_rev.map(|(v, _, _)| v)));
    let now_ms = crate::subagent_glue::current_epoch_ms();
    let (composer, polls) = (&mut ws.workspace.composer, &mut ws.live.subagent_polls);
    cx.update_global::<Pcg, _>(|g, _| {
        let client = &mut g.0;
        let saved = client.selected;
        if let Some(Some(vid)) = pinned
            && let Some(ix) = client.index_of(vid)
        {
            client.selected = ix;
        }
        crate::status_stack_glue::sync_client_status_stack(client, polls, composer, now_ms);
        client.selected = saved;
    });
    cx.notify();
}

/// Arms a single one-shot timer for the earliest finished-process auto-dismiss deadline.
fn schedule_auto_dismiss(ws: &mut Ws, window: &mut Window, now: Instant, cx: &mut Context<Ws>) {
    if !ws.is_live_mode() {
        ws.status_card.bg_sync.dismiss_task = None;
        return;
    }
    let next = cx
        .try_global::<Pcg>()
        .and_then(|g| g.0.next_background_dismiss_at());
    if ws
        .status_card
        .bg_sync
        .dismiss_task
        .as_ref()
        .map(|(at, _)| *at)
        == next
    {
        return;
    }
    let Some(at) = next else {
        ws.status_card.bg_sync.dismiss_task = None;
        return;
    };
    let delay = at.saturating_duration_since(now);
    let task = cx.spawn_in(window, async move |weak, cx| {
        cx.background_executor().timer(delay).await;
        let _ = weak.update_in(cx, |ws, window, cx| {
            let now = cx.background_executor().now();
            ws.status_card.bg_sync.dismiss_task = None;
            let expired = cx.has_global::<Pcg>()
                && cx.update_global::<Pcg, _>(|g, _| g.0.expire_finished_background(now));
            if expired {
                ws.sync_from_client(window, cx);
            } else {
                schedule_auto_dismiss(ws, window, now, cx);
            }
        });
    });
    ws.status_card.bg_sync.dismiss_task = Some((at, task));
}

/// Resets per-window and shared poll tracking when the primary connection comes online.
pub(crate) fn on_connected(ws: &mut Ws, cx: &mut Context<Ws>) {
    ws.status_card.bg_sync.clear();
    if cx.has_global::<SharedBgPoll>() {
        cx.update_global::<SharedBgPoll, _>(|shared, _| shared.clear());
    }
}

/// Synchronizes `process.list` for the displayed tab after client projection or navigation.
pub(crate) fn on_sync(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let now = cx.background_executor().now();
    let seen = crate::hud::seen(ws, window, cx);
    on_sync_at(ws, seen, now, cx);
    schedule_auto_dismiss(ws, window, now, cx);
}

pub(crate) fn on_sync_at(ws: &mut Ws, window_visible: bool, now: Instant, cx: &mut Context<Ws>) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        ws.status_card.bg_sync.clear();
        ws.status_card.bg_sync.last_chat = None;
        ws.status_card.bg_sync.dismiss_task = None;
        return;
    }
    track_chat_visit(ws, &cx.global::<Pcg>().0);
    let expired = cx.update_global::<Pcg, _>(|g, _| {
        g.0.sync_background_deadlines_at(now);
        g.0.expire_finished_background(now)
    });
    if expired {
        reproject_displayed(ws, cx);
    }
    let has_bg = ws.workspace.composer.background_task_count > 0
        || ws
            .workspace
            .composer
            .status_stack
            .background
            .iter()
            .any(|p| {
                !ws.workspace
                    .composer
                    .status_stack
                    .dismissed_background
                    .contains(&p.id)
            });
    if ws.status_card.bg_sync.last_had_bg
        && !has_bg
        && ws.workspace.composer.status_stack.retained_todos.is_empty()
        && !ws.workspace.composer.status_ui.tasks_open
    {
        ws.workspace.composer.status_stack_expanded = false;
    }
    ws.status_card.bg_sync.last_had_bg = has_bg;
    if !pane_visible(ws, window_visible) {
        ws.status_card.bg_sync.clear();
        return;
    }
    let Some(target) = displayed_target(ws, &cx.global::<Pcg>().0) else {
        ws.status_card.bg_sync.clear();
        return;
    };
    let key = (target.view_id, target.binding, target.session_id);
    let changed = ws.status_card.bg_sync.last_synced.as_ref() != Some(&key);
    let roster_new = !target.has_running
        && target.roster_bg > 0
        && target.roster_rev > ws.status_card.bg_sync.last_roster_rev;
    if changed {
        ws.status_card.bg_sync.last_synced = Some(key);
        ws.status_card.bg_sync.last_roster_rev = target.roster_rev;
        let _ = send_refresh(target.view_id, target.binding, now, cx);
        return;
    }
    if roster_new || target.dirty {
        if target.roster_rev > ws.status_card.bg_sync.last_roster_rev {
            ws.status_card.bg_sync.last_roster_rev = target.roster_rev;
        }
        let _ = send_refresh(target.view_id, target.binding, now, cx);
    }
}

pub(crate) fn on_focus_at(ws: &mut Ws, window_visible: bool, now: Instant, cx: &mut Context<Ws>) {
    if !ws.is_live_mode() || !pane_visible(ws, window_visible) || !cx.has_global::<Pcg>() {
        return;
    }
    let Some(target) = displayed_target(ws, &cx.global::<Pcg>().0) else {
        return;
    };
    ws.status_card.bg_sync.last_synced = Some((target.view_id, target.binding, target.session_id));
    ws.status_card.bg_sync.last_roster_rev = target.roster_rev;
    let _ = send_refresh(target.view_id, target.binding, now, cx);
}

/// Runs on the workspace housekeeping tick to drive the 5-second safety-net poll.
pub(crate) fn tick(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let now = cx.background_executor().now();
    let seen = crate::hud::seen(ws, window, cx);
    tick_at(ws, seen, now, cx);
    schedule_auto_dismiss(ws, window, now, cx);
}

pub(crate) fn tick_at(ws: &mut Ws, window_visible: bool, now: Instant, cx: &mut Context<Ws>) {
    on_sync_at(ws, window_visible, now, cx);
    if !ws.is_live_mode() || !pane_visible(ws, window_visible) || !cx.has_global::<Pcg>() {
        return;
    }
    let Some(target) = displayed_target(ws, &cx.global::<Pcg>().0) else {
        return;
    };
    if !target.has_running {
        return;
    }
    let poll_key = (target.view_id, target.binding);
    let prev = cx
        .try_global::<SharedBgPoll>()
        .and_then(|shared| shared.last_poll.get(&poll_key).copied());
    match prev {
        None => record_poll(poll_key, now, cx),
        Some(ts) if now.saturating_duration_since(ts) >= BACKGROUND_POLL_INTERVAL => {
            let _ = send_refresh(target.view_id, target.binding, now, cx);
        }
        Some(_) => {}
    }
}

fn same_bg_row_ignoring_output(a: &BackgroundProcess, b: &BackgroundProcess) -> bool {
    a.id == b.id && a.title == b.title && a.state == b.state && a.exit_code == b.exit_code
}

fn same_stack_ignoring_output(
    current: &StatusStack,
    stack: &StatusStack,
    effective_bg: &[BackgroundProcess],
) -> bool {
    current.todos == stack.todos
        && current.retained_todos == stack.retained_todos
        && current.todo_revision == stack.todo_revision
        && current.dismissed_background == stack.dismissed_background
        && current.control == stack.control
        && current.previews == stack.previews
        && current.dismissed_previews == stack.dismissed_previews
        && current.background.len() == effective_bg.len()
        && current
            .background
            .iter()
            .zip(effective_bg.iter())
            .all(|(a, b)| same_bg_row_ignoring_output(a, b))
}

fn strip_output(rows: &[BackgroundProcess]) -> Vec<BackgroundProcess> {
    rows.iter()
        .map(|row| BackgroundProcess {
            id: row.id.clone(),
            title: row.title.clone(),
            state: row.state,
            exit_code: row.exit_code,
            output: None,
        })
        .collect()
}

/// Copies `stack` (substituting held rows when pending) into `composer.status_stack`,
/// omitting `BackgroundProcess::output` so log-byte churn never forces clones or redraws.
/// Returns `(running_count, is_placeholder)`.
pub(crate) fn sync_composer_stack(
    stack: &StatusStack,
    pending: PendingBackground,
    composer: &mut ComposerState,
) -> (usize, bool) {
    let (held_rows, running, placeholder) = match pending {
        PendingBackground::Held(rows) => {
            let count = rows.len();
            (Some(rows), count, false)
        }
        PendingBackground::Placeholder(count) => (None, count, true),
        PendingBackground::None => {
            let count = stack
                .background
                .iter()
                .filter(|p| {
                    p.state == BackgroundState::Running
                        && !stack.dismissed_background.contains(&p.id)
                })
                .count();
            (None, count, false)
        }
    };
    let effective_bg = held_rows.as_deref().unwrap_or(&stack.background);
    if !same_stack_ignoring_output(&composer.status_stack, stack, effective_bg) {
        composer.status_stack = StatusStack {
            todos: stack.todos.clone(),
            retained_todos: stack.retained_todos.clone(),
            todo_revision: stack.todo_revision,
            background: strip_output(effective_bg),
            dismissed_background: stack.dismissed_background.clone(),
            control: stack.control.clone(),
            previews: stack.previews.clone(),
            dismissed_previews: stack.dismissed_previews.clone(),
        };
    }
    (running, placeholder)
}

/// Returns `true` when `stack`, `bg_count`, or `subagent_count` contains at least one
/// visible section/row for the active interface mode (`simple` hides finished background rows).
pub(crate) fn status_stack_has_items_for_mode(
    stack: &StatusStack,
    bg_count: usize,
    subagent_count: usize,
    busy: bool,
    simple: bool,
) -> bool {
    let has_bg = bg_count > 0
        || (!simple
            && stack
                .background
                .iter()
                .any(|p| !stack.dismissed_background.contains(&p.id)));
    let has_todos = !stack.todos.is_empty() || (!busy && !stack.retained_todos.is_empty());
    let has_control = stack
        .control
        .snapshot
        .as_ref()
        .is_some_and(|s| s.goal.is_some() || s.loop_ctl.is_some() || s.heartbeat.is_some());
    let has_previews = stack
        .previews
        .iter()
        .any(|p| !stack.dismissed_previews.contains(&p.id));
    has_bg || has_todos || has_control || has_previews || subagent_count > 0
}

#[cfg(test)]
#[path = "background_process_sync_tests.rs"]
mod tests;
