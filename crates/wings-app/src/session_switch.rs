//! Session-switch loading, landing-stage gating, and delayed spinner reveal.
//!
//! Switching to an existing session clears the active tab synchronously while
//! `session.resume` or initial paged history is in flight. Keeping landing
//! suppressed for loading or session-bound tabs prevents flashing the centered
//! new-session welcome screen, while a `150ms` quiet window avoids flashing a
//! spinner on fast switches.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Context, EntityId, Global, Subscription, Task};
use wings_protocol::core::{Client, Phase, Tab};
use wings_transcript::model::TranscriptState;

use crate::globals::ProtocolClientGlobal;
use crate::workspace::WingsWorkspace;

/// Quiet delay in milliseconds before revealing the centered loading spinner.
pub const SESSION_LOADING_DELAY_MS: u64 = 150;

/// Quiet delay duration before revealing the centered loading spinner.
pub const SESSION_LOADING_DELAY: Duration = Duration::from_millis(SESSION_LOADING_DELAY_MS);

/// Delay before pairing the centered spinner with Desktop's slow-wait label
/// (`ASSISTANT_THREAD_WAITING_SLOW_RESPONSE`, matching Desktop's 2 s quiet window).
pub const SESSION_LOADING_SLOW_DELAY: Duration = Duration::from_secs(2);

/// Identifies the active loading target so rapid switches reset the quiet window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LoadingKey {
    pub(crate) view_id: u64,
    pub(crate) session_id: String,
}

/// Outcome returned by [`SpinnerDelay::sync`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DelayUpdate {
    /// Whether the transcript should display the centered loading spinner now.
    pub(crate) show: bool,
    /// Generation and wait duration when a new deferred reveal timer must be armed.
    pub(crate) schedule: Option<(u64, Duration)>,
}

/// Pure, clock-injected delay tracker implementing the quiet spinner window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SpinnerDelay {
    key: Option<LoadingKey>,
    started_at: Option<Instant>,
    revealed: bool,
    generation: u64,
}

impl SpinnerDelay {
    /// Synchronizes the delay state against the active `key` at timestamp `now`
    /// using an explicit `threshold`.
    pub(crate) fn sync_with(
        &mut self,
        key: Option<LoadingKey>,
        now: Instant,
        threshold: Duration,
    ) -> DelayUpdate {
        let Some(next_key) = key else {
            self.reset();
            return DelayUpdate {
                show: false,
                schedule: None,
            };
        };
        if self.key.as_ref() != Some(&next_key) {
            self.key = Some(next_key);
            self.started_at = Some(now);
            self.revealed = false;
            self.generation = self.generation.wrapping_add(1).max(1);
            return DelayUpdate {
                show: false,
                schedule: Some((self.generation, threshold)),
            };
        }
        if self.revealed {
            return DelayUpdate {
                show: true,
                schedule: None,
            };
        }
        if self
            .started_at
            .is_some_and(|start| now.saturating_duration_since(start) >= threshold)
        {
            self.revealed = true;
            return DelayUpdate {
                show: true,
                schedule: None,
            };
        }
        DelayUpdate {
            show: false,
            schedule: None,
        }
    }

    /// Synchronizes the delay state against the active `key` at timestamp `now`.
    ///
    /// Changing `key` resets the quiet window and increments `generation` so any
    /// previously scheduled timer becomes a no-op.
    pub(crate) fn sync(&mut self, key: Option<LoadingKey>, now: Instant) -> DelayUpdate {
        self.sync_with(key, now, SESSION_LOADING_DELAY)
    }

    /// Marks the spinner revealed if `generation` matches the active load.
    pub(crate) fn reveal(&mut self, generation: u64) -> bool {
        if self.key.is_some() && self.generation == generation && !self.revealed {
            self.revealed = true;
            return true;
        }
        false
    }

    /// Clears the active load target and bumps `generation` to retire timers.
    pub(crate) fn reset(&mut self) {
        if self.key.is_some() || self.started_at.is_some() || self.revealed {
            self.key = None;
            self.started_at = None;
            self.revealed = false;
            self.generation = self.generation.wrapping_add(1).max(1);
        }
    }
}

#[derive(Default)]
struct SpinnerEntry {
    delay: SpinnerDelay,
    slow_delay: SpinnerDelay,
    timer: Option<Task<()>>,
    slow_timer: Option<Task<()>>,
    _release: Option<Subscription>,
}

#[derive(Default)]
struct SessionSpinnerRegistry {
    entries: HashMap<EntityId, SpinnerEntry>,
}

impl Global for SessionSpinnerRegistry {}

/// Returns `true` when `tab` is bound to an existing or requested session rather
/// than a brand-new draft.
pub(crate) fn tab_has_session(tab: &Tab) -> bool {
    !tab.chat.stored.trim().is_empty()
        || !tab.chat.id.trim().is_empty()
        || tab
            .bot_root
            .as_deref()
            .is_some_and(|root| !root.trim().is_empty())
}

/// Returns `true` when `tab` already holds a renderable row, approval card, or question.
pub(crate) fn tab_has_renderable(tab: &Tab) -> bool {
    tab.rows().iter().any(|r| {
        matches!(
            r.role,
            "user" | "assistant" | "tool" | "tool_call" | "function" | "error"
        ) || !r.text.trim().is_empty()
    }) || !tab.approval_cards().is_empty()
        || tab.show_question()
}

/// The chat `tab` shows while it cannot send yet, without anything having failed.
pub(crate) fn waiting_target(
    client: &Client,
    tab: &Tab,
    has_painted: bool,
) -> Option<(u64, String)> {
    let pending = match client.phase_for(tab) {
        Phase::Connecting => true,
        Phase::Online => {
            !tab.retry
                && (client.opening_tab(tab.view_id)
                    || (tab.history.is_loading() && tab.history.is_unconfirmed()))
        }
        Phase::Lost | Phase::Setup => false,
    };
    let stored = &tab.chat.stored;
    (pending && has_painted && !stored.is_empty() && !client.tab_recovery_restarting(tab))
        .then(|| (tab.view_id, stored.clone()))
}

pub(crate) fn opening_notice(
    tab: &Tab,
    phase: Phase,
    pending: bool,
    paused: bool,
) -> Option<wings_composer::model::ConnectionNotice> {
    use wings_composer::model::ConnectionNotice;
    use wings_i18n::generated::strings;
    // A whole page of tool results folds to a single line. Keep progress
    // visible until the earlier page gives that line some context.
    let folded = tab.history.error.is_none()
        && (pending || tab.history.loading_older())
        && !tab.rows().is_empty()
        && tab
            .rows()
            .iter()
            .all(|row| matches!(row.role, "tool" | "tool_call" | "reasoning" | "function"));
    if paused || folded {
        let message = if !paused {
            strings::ASSISTANT_THREAD_LOADING_SESSION
        } else if phase == Phase::Online {
            strings::ASSISTANT_THREAD_WAITING_SLOW_RESPONSE
        } else {
            strings::DESKTOP_CHAT_RECONNECTING
        };
        return Some(ConnectionNotice {
            message: message.to_owned(),
            can_retry: false,
            reconnecting: true,
        });
    }
    None
}

/// Returns `true` while `tab` has no renderable rows yet, has no
/// surfaced history error, and is awaiting its initial resume or history page.
pub(crate) fn is_session_loading(client: &Client, tab: &Tab, has_renderable: bool) -> bool {
    if has_renderable || tab.history.error.is_some() {
        return false;
    }
    match client.phase_for(tab) {
        Phase::Connecting => return !tab.chat.stored.is_empty() && !tab.retry,
        Phase::Online => {}
        _ => return false,
    }
    let loading_initial_history =
        tab.history.is_loading() && !tab.history.loading_older() && !tab.history.loading_newer();
    client.opening_tab(tab.view_id) || loading_initial_history
}

/// Returns `true` when `tab` is online, empty, and awaiting manual retry after
/// a failed resume or initial history tail read.
pub(crate) fn is_session_load_failed(client: &Client, tab: &Tab, has_renderable: bool) -> bool {
    !has_renderable
        && client.phase_for(tab) == Phase::Online
        && (tab.history.tail_failed() || (tab.retry && !client.opening_tab(tab.view_id)))
}

/// Updates `transcript`'s session-loading flags for the active `tab`.
pub(crate) fn sync_loading(
    client: &Client,
    tab: &Tab,
    has_renderable: bool,
    same_view: bool,
    transcript: &mut TranscriptState,
) {
    let failed = is_session_load_failed(client, tab, has_renderable);
    let loading = !failed && is_session_loading(client, tab, has_renderable);
    transcript.session_loading = loading;
    transcript.session_load_failed = failed;
    transcript.has_session = tab_has_session(tab);
    if !loading || !same_view {
        transcript.show_session_spinner = false;
        transcript.session_loading_slow = false;
    }
}

/// Resets `transcript`'s session-loading flags when no tab is selected.
pub(crate) fn clear_loading(transcript: &mut TranscriptState) {
    transcript.session_loading = false;
    transcript.session_load_failed = false;
    transcript.has_session = false;
    transcript.show_session_spinner = false;
    transcript.session_loading_slow = false;
}

/// Returns `true` when the workspace should render the centered fresh-draft
/// landing stage instead of the docked transcript stage.
pub(crate) fn is_landing_stage(transcript: &TranscriptState, show_connect: bool) -> bool {
    transcript.messages.is_empty()
        && !transcript.hide_welcome
        && !show_connect
        && !transcript.session_loading
        && !transcript.has_session
}

fn active_loading_key(ws: &WingsWorkspace, cx: &Context<WingsWorkspace>) -> LoadingKey {
    let view_id = cx
        .try_global::<ProtocolClientGlobal>()
        .and_then(|g| g.0.tabs.get(g.0.selected))
        .map_or(0, |tab| tab.view_id);
    LoadingKey {
        view_id,
        session_id: ws.workspace.active_session_id.clone().unwrap_or_default(),
    }
}

fn release_entity(entity: EntityId, app: &mut App) {
    if app.has_global::<SessionSpinnerRegistry>() {
        app.update_global::<SessionSpinnerRegistry, _>(|reg, _| {
            reg.entries.remove(&entity);
        });
    }
}

/// Keeps `ws.workspace.transcript.show_session_spinner` synchronized with a
/// single per-window `150ms` timer canceled immediately when loading settles or
/// switches to another session.
pub(crate) fn sync_spinner(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let entity = cx.entity_id();
    let active = ws.shell.active_nav.is_native()
        && ws.workspace.transcript.session_loading
        && ws.workspace.transcript.messages.is_empty();
    if !active {
        ws.workspace.transcript.show_session_spinner = false;
        ws.workspace.transcript.session_loading_slow = false;
        release_entity(entity, cx);
        return;
    }
    let key = active_loading_key(ws, cx);
    let now = cx.background_executor().now();
    let (update, slow_update, needs_watch) =
        cx.update_default_global::<SessionSpinnerRegistry, _>(|reg, _| {
            let entry = reg.entries.entry(entity).or_default();
            let update = entry.delay.sync(Some(key.clone()), now);
            let slow_update =
                entry
                    .slow_delay
                    .sync_with(Some(key), now, SESSION_LOADING_SLOW_DELAY);
            if update.schedule.is_some() || update.show {
                entry.timer = None;
            }
            if slow_update.schedule.is_some() || slow_update.show {
                entry.slow_timer = None;
            }
            (update, slow_update, entry._release.is_none())
        });
    ws.workspace.transcript.show_session_spinner = update.show;
    ws.workspace.transcript.session_loading_slow = slow_update.show;
    if needs_watch {
        let sub = cx.on_release(move |_, app| release_entity(entity, app));
        cx.update_global::<SessionSpinnerRegistry, _>(|reg, _| {
            if let Some(entry) = reg.entries.get_mut(&entity) {
                entry._release = Some(sub);
            }
        });
    }
    if let Some((generation, delay)) = update.schedule {
        spawn_reveal_timer(generation, delay, false, cx);
    }
    if let Some((generation, delay)) = slow_update.schedule {
        spawn_reveal_timer(generation, delay, true, cx);
    }
}

fn spawn_reveal_timer(
    generation: u64,
    delay: Duration,
    is_slow: bool,
    cx: &mut Context<WingsWorkspace>,
) {
    let entity = cx.entity_id();
    let timer = cx.background_executor().timer(delay);
    let task = cx.spawn(async move |weak, cx| {
        timer.await;
        let _ = weak.update(cx, |this, cx| {
            let entity = cx.entity_id();
            let still_loading = this.shell.active_nav.is_native()
                && this.workspace.transcript.session_loading
                && this.workspace.transcript.messages.is_empty();
            if !still_loading {
                this.workspace.transcript.show_session_spinner = false;
                this.workspace.transcript.session_loading_slow = false;
                release_entity(entity, cx);
                return;
            }
            let revealed = if cx.has_global::<SessionSpinnerRegistry>() {
                cx.update_global::<SessionSpinnerRegistry, _>(|reg, _| {
                    let Some(entry) = reg.entries.get_mut(&entity) else {
                        return false;
                    };
                    let tracker = if is_slow {
                        &mut entry.slow_delay
                    } else {
                        &mut entry.delay
                    };
                    let ok = tracker.reveal(generation);
                    if ok {
                        if is_slow {
                            entry.slow_timer = None;
                        } else {
                            entry.timer = None;
                        }
                    }
                    ok
                })
            } else {
                false
            };
            if revealed {
                if is_slow {
                    this.workspace.transcript.show_session_spinner = true;
                    this.workspace.transcript.session_loading_slow = true;
                } else {
                    this.workspace.transcript.show_session_spinner = true;
                }
                cx.notify();
            }
        });
    });
    cx.update_global::<SessionSpinnerRegistry, _>(|reg, _| {
        if let Some(entry) = reg.entries.get_mut(&entity) {
            if is_slow {
                entry.slow_timer = Some(task);
            } else {
                entry.timer = Some(task);
            }
        }
    });
}

#[cfg(test)]
#[path = "session_switch_slow_tests.rs"]
mod slow_tests;
#[cfg(test)]
#[path = "session_switch_tests.rs"]
mod tests;
