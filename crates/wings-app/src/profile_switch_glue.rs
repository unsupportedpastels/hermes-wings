//! Live workspace glue wiring `wings_protocol::core::profile_switch` to
//! `wings_shell::switch_indicator` with generation-fenced transition timers.
//!
//! Tracks pending agent switches (`2s` `Slow`, `10s` `Stalled`), paint-first
//! hydration-sync wakes (`30s` `Syncing` badge cleared only by the owning
//! generation), and terminal `Failed` strips with `Retry` and `Dismiss`.

use std::cell::Cell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Context, Div, EntityId, Global, Task, Window};
use wings_protocol::core::Client;
use wings_protocol::core::profile_switch::{
    HYDRATION_SYNC_TIMEOUT, ProfileSwitch, SWITCH_SLOW, SWITCH_STALLED, SwitchIndicator,
};
use wings_shell::model::ShellActionHandler;
use wings_shell::switch_indicator::{
    SWITCH_INDICATOR_CMD_DISMISS, SWITCH_INDICATOR_CMD_RETRY, render_switch_indicator,
};
use wings_ui::Theme;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

const MAX_TIMER_ENTRIES: usize = 64;

thread_local! {
    static PENDING_TRANSITION: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimerStage {
    Slow { slot: u64, started: Instant },
    Stalled { slot: u64, started: Instant },
    SyncExpire { generation: u64, started: Instant },
}

#[derive(Default)]
struct WorkspaceSwitchTimers {
    armed_stage: Option<TimerStage>,
    fired_stage: Option<TimerStage>,
    transition_task: Option<Task<()>>,
    hydration_task: Option<Task<()>>,
}

#[derive(Default)]
struct SwitchTimerRegistry(HashMap<EntityId, WorkspaceSwitchTimers>);

impl Global for SwitchTimerRegistry {}

fn next_timer_stage(
    state: &ProfileSwitch,
    active_slot: u64,
    now: Instant,
) -> Option<(TimerStage, Duration)> {
    if state
        .failure
        .as_ref()
        .is_some_and(|(_, slot)| *slot == active_slot)
    {
        return None;
    }
    if let Some(pending) = &state.pending
        && pending.slot == active_slot
    {
        let elapsed = now.saturating_duration_since(pending.started);
        if elapsed < SWITCH_SLOW {
            return Some((
                TimerStage::Slow {
                    slot: active_slot,
                    started: pending.started,
                },
                SWITCH_SLOW - elapsed,
            ));
        }
        if elapsed < SWITCH_STALLED {
            return Some((
                TimerStage::Stalled {
                    slot: active_slot,
                    started: pending.started,
                },
                SWITCH_STALLED - elapsed,
            ));
        }
        return None;
    }
    if let Some(syncing) = &state.syncing {
        let elapsed = now.saturating_duration_since(syncing.started);
        if elapsed < HYDRATION_SYNC_TIMEOUT {
            return Some((
                TimerStage::SyncExpire {
                    generation: syncing.generation,
                    started: syncing.started,
                },
                HYDRATION_SYNC_TIMEOUT - elapsed,
            ));
        }
    }
    None
}

/// Returns the wait duration until the next visible [`SwitchIndicator`] stage
/// transition at `now`, or `None` when idle, stalled, failed, or expired.
pub(crate) fn next_transition_delay(
    state: &ProfileSwitch,
    active_slot: u64,
    now: Instant,
) -> Option<Duration> {
    next_timer_stage(state, active_slot, now).map(|(_, delay)| delay)
}

/// Records whether `client` currently has an upcoming indicator transition so
/// status-bar cadence can stay responsive without touching `Client` locks.
pub(crate) fn sync_snapshot(client: &Client, now: Instant) {
    PENDING_TRANSITION
        .set(next_transition_delay(&client.profile_switch, client.agent_slot(), now).is_some());
}

/// Returns `true` when the last synced client snapshot had an upcoming switch
/// indicator deadline (`Slow`, `Stalled`, or `Syncing` expiry).
pub(crate) fn has_pending_transition() -> bool {
    PENDING_TRANSITION.get()
}

fn clear_timers(id: EntityId, cx: &mut App) {
    PENDING_TRANSITION.set(false);
    if cx.has_global::<SwitchTimerRegistry>() {
        cx.update_global::<SwitchTimerRegistry, _>(|reg, _| {
            reg.0.remove(&id);
        });
    }
}

fn sync_transition_timer(
    entity_id: EntityId,
    next: Option<(TimerStage, Duration)>,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    PENDING_TRANSITION.set(next.is_some());
    let Some((stage, delay)) = next else {
        cx.update_default_global::<SwitchTimerRegistry, _>(|reg, _| {
            if let Some(entry) = reg.0.get_mut(&entity_id) {
                entry.armed_stage = None;
                entry.fired_stage = None;
                entry.transition_task = None;
            }
        });
        return;
    };
    let already_handled = cx.update_default_global::<SwitchTimerRegistry, _>(|reg, _| {
        if reg.0.len() >= MAX_TIMER_ENTRIES && !reg.0.contains_key(&entity_id) {
            reg.0.clear();
        }
        let entry = reg.0.entry(entity_id).or_default();
        if entry.armed_stage == Some(stage) || entry.fired_stage == Some(stage) {
            true
        } else {
            entry.armed_stage = Some(stage);
            false
        }
    });
    if already_handled {
        return;
    }
    let task = cx.spawn_in(window, async move |weak, cx| {
        cx.background_executor().timer(delay).await;
        let _ = weak.update_in(cx, |this, win, cx| {
            let still_current = cx.update_default_global::<SwitchTimerRegistry, _>(|reg, _| {
                if let Some(entry) = reg.0.get_mut(&entity_id)
                    && entry.armed_stage == Some(stage)
                {
                    entry.armed_stage = None;
                    entry.fired_stage = Some(stage);
                    entry.transition_task = None;
                    return true;
                }
                false
            });
            if still_current {
                sync_at(this, Instant::now(), win, cx);
                cx.notify();
            }
        });
    });
    cx.update_default_global::<SwitchTimerRegistry, _>(|reg, _| {
        if let Some(entry) = reg.0.get_mut(&entity_id)
            && entry.armed_stage == Some(stage)
        {
            entry.transition_task = Some(task);
        }
    });
}

fn arm_hydration_timeout(
    entity_id: EntityId,
    profile: String,
    generation: u64,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let task = cx.spawn_in(window, async move |weak, cx| {
        cx.background_executor().timer(HYDRATION_SYNC_TIMEOUT).await;
        let _ = weak.update_in(cx, |this, win, cx| {
            let cleared = cx.has_global::<Pcg>()
                && cx.update_global::<Pcg, _>(|g, _| {
                    g.0.clear_own_hydration_sync(&profile, generation)
                });
            if cleared {
                sync_at(this, Instant::now(), win, cx);
                cx.notify();
            }
        });
    });
    cx.update_default_global::<SwitchTimerRegistry, _>(|reg, _| {
        if reg.0.len() >= MAX_TIMER_ENTRIES && !reg.0.contains_key(&entity_id) {
            reg.0.clear();
        }
        reg.0.entry(entity_id).or_default().hydration_task = Some(task);
    });
}

/// Starts tracking an in-flight profile switch to `profile` at `now`.
pub(crate) fn begin(
    ws: &mut WingsWorkspace,
    profile: &str,
    now: Instant,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    cx.update_global::<Pcg, _>(|g, _| g.0.begin_profile_switch(profile, now));
    sync_at(ws, now, window, cx);
    cx.notify();
}

/// Settles the active profile switch, drains any paint-first hydration-sync
/// wake, and arms or clears the next stage-transition timer at `now`.
pub(crate) fn sync_at(
    ws: &mut WingsWorkspace,
    now: Instant,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let entity_id = cx.entity_id();
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        clear_timers(entity_id, cx);
        return;
    }
    let (wake_started, next_stage) = cx.update_global::<Pcg, _>(|g, _| {
        g.0.settle_profile_switch();
        let wake = g.0.take_hydration_sync_wake().and_then(|profile| {
            g.0.begin_hydration_sync(&profile, now)
                .map(|generation| (profile, generation))
        });
        let next = next_timer_stage(&g.0.profile_switch, g.0.agent_slot(), now);
        (wake, next)
    });
    if let Some((profile, generation)) = wake_started {
        arm_hydration_timeout(entity_id, profile, generation, window, cx);
    }
    sync_transition_timer(entity_id, next_stage, window, cx);
    let g = &cx.global::<Pcg>().0;
    let pending = g.profile_switch.pending.as_ref();
    let pending = pending.filter(|p| p.slot == g.agent_slot());
    let opens_own_chat = pending.is_some_and(|p| {
        g.tabs.get(g.selected).is_some_and(|t| {
            (!t.chat.id.is_empty() || !t.chat.stored.is_empty())
                && t.profile.trim().eq_ignore_ascii_case(p.profile.trim())
        })
    });
    ws.workspace.composer.status_ui.send_target = pending
        .filter(|_| !opens_own_chat)
        .map(|p| p.profile.clone());
    crate::live_bridge::native_notify::poll_pending_activate_at(ws, now, window, cx);
}

/// Reads the current [`SwitchIndicator`] state at `now`.
pub(crate) fn indicator(ws: &WingsWorkspace, now: Instant, cx: &App) -> SwitchIndicator {
    if !ws.is_live_mode() {
        return SwitchIndicator::Idle;
    }
    cx.try_global::<Pcg>()
        .map_or(SwitchIndicator::Idle, |g| g.0.switch_indicator(now))
}

/// Renders the profile-switch indicator for `ws` when visible at `now`.
pub(crate) fn render_indicator(
    ws: &WingsWorkspace,
    now: Instant,
    theme: &Theme,
    on_action: &ShellActionHandler,
    cx: &App,
) -> Option<Div> {
    let state = indicator(ws, now, cx);
    render_switch_indicator(&state, theme, Some(on_action))
}

/// Handles `profile-switch:retry` and `profile-switch:dismiss` commands.
pub(crate) fn handle_command(
    ws: &mut WingsWorkspace,
    cmd_id: &str,
    now: Instant,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    match cmd_id {
        SWITCH_INDICATOR_CMD_RETRY => {
            if ws.is_live_mode() && cx.has_global::<Pcg>() {
                cx.update_global::<Pcg, _>(|g, _| g.0.retry_profile_switch(now));
                ws.sync_live_after(window, cx);
                sync_at(ws, now, window, cx);
            }
            cx.notify();
            true
        }
        SWITCH_INDICATOR_CMD_DISMISS => {
            if ws.is_live_mode() && cx.has_global::<Pcg>() {
                cx.update_global::<Pcg, _>(|g, _| g.0.dismiss_profile_switch_failure());
                sync_at(ws, now, window, cx);
            }
            cx.notify();
            true
        }
        _ => false,
    }
}

impl WingsWorkspace {
    /// Starts tracking an in-flight agent profile switch for the stage indicator.
    pub fn begin_profile_switch_indicator(
        &mut self,
        profile: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        begin(self, profile, Instant::now(), window, cx);
    }

    /// Settles profile-switch state, drains hydration-sync wakes, and updates timers.
    pub fn sync_profile_switch_indicator(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        sync_at(self, Instant::now(), window, cx);
    }

    /// Dispatches `profile-switch:retry` or `profile-switch:dismiss` commands.
    pub fn handle_profile_switch_command(
        &mut self,
        cmd_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        handle_command(self, cmd_id, Instant::now(), window, cx)
    }

    /// Renders the profile-switch pill, badge, or strip when currently visible.
    pub fn render_profile_switch_indicator(
        &self,
        theme: &Theme,
        on_action: &ShellActionHandler,
        cx: &App,
    ) -> Option<Div> {
        render_indicator(self, Instant::now(), theme, on_action, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::ConnectionMode;
    use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use wings_protocol::api::{Command, Connection};
    use wings_protocol::core::Phase;
    use wings_shell::model::{ShellState, action_handler};

    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            PENDING_TRANSITION.set(false);
        }
    }

    fn live_client() -> (Client, UnboundedReceiver<Command>) {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "http://127.0.0.1:8642".into(),
            profile: "default".into(),
            ..Default::default()
        });
        while rx.try_recv().is_ok() {}
        (c, rx)
    }

    #[test]
    fn next_transition_delay_covers_slow_stalled_syncing_and_terminal_states() {
        let _guard = Reset;
        let (mut c, _rx) = live_client();
        let slot = c.agent_slot();
        let t0 = Instant::now();
        assert_eq!(next_transition_delay(&c.profile_switch, slot, t0), None);

        c.phase = Phase::Connecting;
        c.begin_profile_switch("lab", t0);
        assert_eq!(
            next_transition_delay(&c.profile_switch, slot, t0),
            Some(SWITCH_SLOW)
        );
        assert_eq!(
            next_transition_delay(&c.profile_switch, slot, t0 + SWITCH_SLOW),
            Some(SWITCH_STALLED - SWITCH_SLOW)
        );
        assert_eq!(
            next_transition_delay(&c.profile_switch, slot, t0 + SWITCH_STALLED),
            None
        );

        sync_snapshot(&c, t0);
        assert!(has_pending_transition());
        assert_eq!(
            super::super::status_tick_interval(&ShellState::default()),
            Duration::from_secs(1)
        );

        // Wrong slot yields no deadline.
        assert_eq!(next_transition_delay(&c.profile_switch, slot + 1, t0), None);

        // Failure is terminal.
        c.phase = Phase::Lost;
        c.settle_profile_switch();
        assert_eq!(next_transition_delay(&c.profile_switch, slot, t0), None);
        sync_snapshot(&c, t0);
        assert!(!has_pending_transition());

        // Hydration sync expires after 30s.
        c.dismiss_profile_switch_failure();
        let _ = c.begin_hydration_sync("lab", t0).expect("syncing");
        assert_eq!(
            next_transition_delay(&c.profile_switch, slot, t0 + Duration::from_secs(10)),
            Some(Duration::from_secs(20))
        );
        assert_eq!(
            next_transition_delay(&c.profile_switch, slot, t0 + HYDRATION_SYNC_TIMEOUT),
            None
        );
    }

    #[gpui::test]
    fn profile_switch_glue_handles_stages_hydration_timeout_retry_and_dismiss(
        cx: &mut gpui::TestAppContext,
    ) {
        install_test_guards();
        let _guard = Reset;
        let (mut client, mut rx) = live_client();
        client.phase = Phase::Connecting;
        cx.update(|cx| cx.set_global(Pcg(client)));
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connecting,
                RuntimeOptions::default(),
                cx,
            )
        });
        let t0 = Instant::now();
        let theme = Theme::dark();
        let noop = action_handler(|_, _, _| {});

        win.update(cx, |ws, w, cx| {
            assert!(!handle_command(ws, "other:cmd", t0, w, cx));
            begin(ws, "lab", t0, w, cx);
            assert_eq!(indicator(ws, t0, cx), SwitchIndicator::Pending);
            assert!(render_indicator(ws, t0, &theme, &noop, cx).is_none());
            let target = |ws: &WingsWorkspace| {
                let to = &ws.workspace.composer.status_ui.send_target;
                to.clone()
            };
            assert_eq!(target(ws).as_deref(), Some("lab"));
            assert_eq!(
                indicator(ws, t0 + SWITCH_SLOW, cx),
                SwitchIndicator::Slow("lab".into())
            );
            assert!(render_indicator(ws, t0 + SWITCH_SLOW, &theme, &noop, cx).is_some());
            assert_eq!(
                indicator(ws, t0 + SWITCH_STALLED, cx),
                SwitchIndicator::Stalled("lab".into())
            );

            // Transition to Lost -> Failed strip.
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost);
            sync_at(ws, t0 + SWITCH_STALLED, w, cx);
            assert_eq!(
                indicator(ws, t0 + SWITCH_STALLED, cx),
                SwitchIndicator::Failed("lab".into())
            );
            assert!(render_indicator(ws, t0 + SWITCH_STALLED, &theme, &noop, cx).is_some());

            // Retry restarts switch when dial can proceed, or stays failed when one_use.
            cx.update_global::<Pcg, _>(|g, _| g.0.one_use = true);
            assert!(handle_command(
                ws,
                SWITCH_INDICATOR_CMD_RETRY,
                t0 + SWITCH_STALLED,
                w,
                cx
            ));
            assert_eq!(
                indicator(ws, t0 + SWITCH_STALLED, cx),
                SwitchIndicator::Failed("lab".into())
            );
            assert!(rx.try_recv().is_err());

            // Retry redials when the connection is reusable.
            cx.update_global::<Pcg, _>(|g, _| g.0.one_use = false);
            assert!(handle_command(
                ws,
                SWITCH_INDICATOR_CMD_RETRY,
                t0 + SWITCH_STALLED,
                w,
                cx
            ));
            assert!(
                std::iter::from_fn(|| rx.try_recv().ok())
                    .any(|cmd| matches!(cmd, Command::Connect(_)))
            );
            assert_eq!(
                indicator(ws, t0 + SWITCH_STALLED, cx),
                SwitchIndicator::Pending
            );

            // Fail again and verify dismiss clears the failure strip.
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost);
            sync_at(ws, t0 + SWITCH_STALLED, w, cx);
            assert_eq!(
                indicator(ws, t0 + SWITCH_STALLED, cx),
                SwitchIndicator::Failed("lab".into())
            );
            assert!(handle_command(
                ws,
                SWITCH_INDICATOR_CMD_DISMISS,
                t0 + SWITCH_STALLED,
                w,
                cx
            ));
            assert_eq!(
                indicator(ws, t0 + SWITCH_STALLED, cx),
                SwitchIndicator::Idle
            );

            // Queued paint-first hydration wake starts syncing badge and is owned by timer.
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs[0].profile = "lab".into();
                g.0.profile_switch.pending_sync = Some("lab".into());
            });
            sync_at(ws, t0, w, cx);
            assert_eq!(
                indicator(ws, t0, cx),
                SwitchIndicator::Syncing("lab".into())
            );
        })
        .expect("window update");

        // Advancing virtual clock past 30s clears the owning hydration sync badge.
        cx.background_executor
            .advance_clock(HYDRATION_SYNC_TIMEOUT + Duration::from_secs(1));
        cx.run_until_parked();
        win.update(cx, |ws, _, cx| {
            assert_eq!(indicator(ws, t0, cx), SwitchIndicator::Idle);
        })
        .expect("post-timeout check");
    }

    #[gpui::test]
    fn workspace_dispatch_covers_switch_stages_expiry_retry_and_dismiss(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::globals::register_globals;
        use gpui::VisualTestContext;
        use wings_shell::model::ShellAction;

        install_test_guards();
        let _guard = Reset;
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:8642".into(),
            profile: "default".into(),
            token: ["test", "session", "token"].join("-"),
            ..Default::default()
        });
        while rx.try_recv().is_ok() {}
        client.phase = Phase::Online;
        client.refresh_agents();
        let roster_id = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|c| match c {
                Command::Rpc { id, .. } => Some(id),
                _ => None,
            })
            .unwrap();
        client.event(wings_protocol::api::Event::Result {
            id: roster_id,
            result: Ok(serde_json::json!({
                "profiles": [
                    {"name": "default", "last_session": null, "canonical_session": null, "worker_session": null},
                    {"name": "lab", "last_session": null, "canonical_session": null, "worker_session": null}
                ]
            })),
        });
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(Pcg(client));
        });
        let mut loaded = LoadedWorkspace::empty(Some("http://127.0.0.1:8642".into()));
        loaded.create_new_chat(None);
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, Default::default(), cx)
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);

        // 1. Selecting another agent invokes begin_profile_switch_indicator via open_agent.
        win.update(&mut vcx, |ws, w, cx| {
            ws.open_agent("lab".into(), false, w, cx);
            assert_eq!(indicator(ws, Instant::now(), cx), SwitchIndicator::Pending);
        })
        .unwrap();
        let mut lab_rx = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|c| match c {
                Command::Fork { commands, .. } => Some(commands),
                _ => None,
            })
            .unwrap();
        while lab_rx.try_recv().is_ok() {}
        vcx.refresh().unwrap();
        assert!(vcx.debug_bounds("portal-switch-indicator").is_none());

        // 2. 2s Slow and 10s Stalled transitions mount the indicator via wrap_stage.
        for (elapsed, expected, sel) in [
            (
                SWITCH_SLOW,
                SwitchIndicator::Slow("lab".into()),
                "portal-switch-indicator-slow",
            ),
            (
                SWITCH_STALLED,
                SwitchIndicator::Stalled("lab".into()),
                "portal-switch-indicator-stalled",
            ),
        ] {
            win.update(&mut vcx, |ws, w, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.profile_switch.pending.as_mut().unwrap().started =
                        Instant::now() - elapsed - Duration::from_millis(50);
                });
                ws.sync_from_client(w, cx);
                cx.notify();
                assert_eq!(indicator(ws, Instant::now(), cx), expected);
            })
            .unwrap();
            vcx.refresh().unwrap();
            assert!(vcx.debug_bounds("portal-switch-indicator").is_some());
            assert!(vcx.debug_bounds(sel).is_some(), "missing {sel}");
        }

        // 3. Lost -> Failed; ShellAction::RunCommand(retry) redials without unknown toast.
        win.update(&mut vcx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost);
            ws.sync_profile_switch_indicator(w, cx);
            assert_eq!(
                indicator(ws, Instant::now(), cx),
                SwitchIndicator::Failed("lab".into())
            );
            let before = ws.shell.toasts.len();
            ws.handle_shell_action(
                ShellAction::RunCommand(SWITCH_INDICATOR_CMD_RETRY.into()),
                w,
                cx,
            );
            assert_eq!(ws.shell.toasts.len(), before);
            assert_eq!(indicator(ws, Instant::now(), cx), SwitchIndicator::Pending);
        })
        .unwrap();
        assert!(
            std::iter::from_fn(|| lab_rx.try_recv().ok())
                .any(|c| matches!(c, Command::Connect(ref conn) if conn.profile == "lab"))
        );

        // 4. Lost -> Failed; ShellAction::RunCommand(dismiss) clears strip without unknown toast.
        win.update(&mut vcx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost);
            ws.sync_profile_switch_indicator(w, cx);
            let before = ws.shell.toasts.len();
            ws.handle_shell_action(
                ShellAction::RunCommand(SWITCH_INDICATOR_CMD_DISMISS.into()),
                w,
                cx,
            );
            assert_eq!(ws.shell.toasts.len(), before);
            assert_eq!(indicator(ws, Instant::now(), cx), SwitchIndicator::Idle);

            // 5. Paint-first hydration wake renders Syncing and expires after 30s.
            cx.update_global::<Pcg, _>(|g, _| {
                let sel = g.0.selected;
                g.0.tabs[sel].profile = "lab".into();
                g.0.profile_switch.pending_sync = Some("lab".into());
            });
            ws.sync_from_client(w, cx);
            cx.notify();
            assert_eq!(
                indicator(ws, Instant::now(), cx),
                SwitchIndicator::Syncing("lab".into())
            );
        })
        .unwrap();
        vcx.refresh().unwrap();
        assert!(
            vcx.debug_bounds("portal-switch-indicator-syncing")
                .is_some()
        );

        vcx.background_executor
            .advance_clock(HYDRATION_SYNC_TIMEOUT + Duration::from_secs(1));
        vcx.run_until_parked();
        vcx.refresh().unwrap();
        win.update(&mut vcx, |ws, _, cx| {
            assert_eq!(indicator(ws, Instant::now(), cx), SwitchIndicator::Idle);
        })
        .unwrap();
        assert!(vcx.debug_bounds("portal-switch-indicator").is_none());
    }

    #[gpui::test]
    fn send_target_suppressed_when_opening_agents_own_chat(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let _guard = Reset;
        let (mut client, _rx) = live_client();
        client.phase = Phase::Connecting;
        client.tabs[0].profile = "lab".into();
        client.tabs[0].chat.stored = "sess-lab-1".into();
        cx.update(|cx| cx.set_global(Pcg(client)));
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connecting,
                RuntimeOptions::default(),
                cx,
            )
        });
        let t0 = Instant::now();
        win.update(cx, |ws, w, cx| {
            // Opening an existing chat of the same agent suppresses send_target.
            begin(ws, "lab", t0, w, cx);
            assert_eq!(ws.workspace.composer.status_ui.send_target, None);

            // Switching to a different agent while viewing `lab`'s chat still shows send_target.
            begin(ws, "ops", t0, w, cx);
            assert_eq!(
                ws.workspace.composer.status_ui.send_target.as_deref(),
                Some("ops")
            );

            // Opening a brand-new chat (no id/stored yet) for `lab` still shows send_target.
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs[0].chat.id.clear();
                g.0.tabs[0].chat.stored.clear();
            });
            begin(ws, "lab", t0, w, cx);
            assert_eq!(
                ws.workspace.composer.status_ui.send_target.as_deref(),
                Some("lab")
            );
        })
        .unwrap();
    }
}
