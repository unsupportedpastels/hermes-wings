//! Drives `/handoff` to a final state and checks silent turns against the
//! gateway with `session.active_list`.
use std::collections::HashMap;
use std::time::Duration;

use gpui::{App, AsyncApp, BorrowAppContext, Context, FutureExt, Global, WindowHandle};
use serde_json::Value;
use wings_i18n::generated::strings;
use wings_protocol::core::Client;
use wings_protocol::core::active_sessions::{
    LIVE_TURN_PROBE_TIMEOUT, LiveTurnProbe, LiveTurnVerdict, LiveTurnWatch, live_turn_verdict,
};
use wings_protocol::core::handoff::{
    HANDOFF_DEADLINE, HANDOFF_POLL_INTERVAL, HandoffOutcome, HandoffReply, HandoffTarget,
    handoff_platform_matches, handoff_progress, handoff_timeout_outcome,
};
use wings_shell::model::ToastTone;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{focus_displayed_view_guard, restore_view_guard};
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

/// One watch per process, because every window shares the protocol client.
#[derive(Default)]
struct LiveTurns {
    watch: LiveTurnWatch,
    timer_armed: bool,
}

impl Global for LiveTurns {}

/// Monotonic generation token per session so only the latest active poller can
/// complete or fail a handoff when replies omit `platform`.
#[derive(Default)]
struct ActiveHandoffs {
    next_token: u64,
    by_session: HashMap<String, u64>,
}

impl Global for ActiveHandoffs {}

fn claim_handoff(session_id: &str, cx: &mut App) -> u64 {
    cx.update_default_global::<ActiveHandoffs, _>(|active, _| {
        active.next_token = active.next_token.wrapping_add(1).max(1);
        let token = active.next_token;
        active.by_session.insert(session_id.to_owned(), token);
        token
    })
}

fn is_current_in_app(session_id: &str, token: u64, cx: &App) -> bool {
    cx.try_global::<ActiveHandoffs>()
        .is_some_and(|active| active.by_session.get(session_id) == Some(&token))
}

fn is_current_handoff(session_id: &str, token: u64, cx: &mut AsyncApp) -> bool {
    cx.update(|cx| is_current_in_app(session_id, token, cx))
}

fn release_handoff(session_id: &str, token: u64, cx: &mut App) {
    if cx.has_global::<ActiveHandoffs>() {
        cx.update_global::<ActiveHandoffs, _>(|active, _| {
            if active.by_session.get(session_id) == Some(&token) {
                active.by_session.remove(session_id);
            }
        });
    }
}

fn project_pinned(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let saved = if ws.is_live_mode() && ws.live.multi_window_pinned && cx.has_global::<Pcg>() {
        let displayed = ws
            .live
            .last_timeline_rev
            .map(|(v, _, _)| v)
            .or_else(|| displayed_view_id(ws));
        cx.update_global::<Pcg, _>(|g, _| focus_displayed_view_guard(&mut g.0, displayed))
            .and_then(|(_, prev)| prev)
    } else {
        None
    };
    ws.project_client_now(cx);
    if saved.is_some() && cx.has_global::<Pcg>() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, saved));
    }
}

fn workspace_windows(cx: &App) -> Vec<WindowHandle<WingsWorkspace>> {
    cx.windows()
        .into_iter()
        .filter_map(|h| h.downcast::<WingsWorkspace>())
        .collect()
}

fn sync_live_turns_on_any_window(cx: &mut App) {
    for handle in workspace_windows(cx) {
        let live = handle.read(cx).is_ok_and(WingsWorkspace::is_live_mode);
        if live
            && handle
                .update(cx, |ws, _, cx| ws.sync_live_turns(cx))
                .is_ok()
        {
            break;
        }
    }
}

fn project_all_live_windows(cx: &mut App) {
    for handle in workspace_windows(cx) {
        let _ = handle.update(cx, |ws, _, cx| {
            if ws.is_live_mode() {
                project_pinned(ws, cx);
                cx.notify();
            }
        });
    }
}

fn arm_live_turn_timer(delay: Duration, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        // Disarm first, then dispatch through any surviving live workspace.
        cx.update(|cx| {
            cx.update_default_global::<LiveTurns, _>(|turns, _| turns.timer_armed = false);
            sync_live_turns_on_any_window(cx);
        });
    })
    .detach();
}

fn check_live_turn(probe: LiveTurnProbe, cx: &mut App) {
    let reply = cx.update_global::<Pcg, _>(|g, _| g.0.probe_live_turn(&probe));
    cx.spawn(async move |cx| {
        let answer = match reply {
            Some(reply) => reply_within(reply, LIVE_TURN_PROBE_TIMEOUT, cx).await.ok(),
            None => None,
        };
        let verdict = answer.map_or(LiveTurnVerdict::Unknown, |v| {
            live_turn_verdict(&v, &probe.session_id)
        });
        let settled = on_client(cx, |c| c.settle_live_turn(&probe, verdict)) == Some(true);
        let now = cx.background_executor().now();
        cx.update(|cx| {
            cx.update_default_global::<LiveTurns, _>(|t, _| t.watch.answered(&probe, now));
            if settled {
                project_all_live_windows(cx);
            }
            sync_live_turns_on_any_window(cx);
        });
    })
    .detach();
}

fn on_client<R>(cx: &mut AsyncApp, f: impl FnOnce(&mut Client) -> R) -> Option<R> {
    cx.update(|cx| {
        cx.has_global::<Pcg>()
            .then(|| cx.update_global::<Pcg, _>(|g, _| f(&mut g.0)))
    })
}

/// Waits for a reply, treating a timeout or dropped request as an error.
async fn reply_within(
    reply: HandoffReply,
    limit: Duration,
    cx: &AsyncApp,
) -> Result<Value, String> {
    let executor = cx.background_executor().clone();
    let received = reply.recv().with_timeout(limit, &executor).await;
    match received {
        Ok(Ok(result)) => result,
        _ => Err("The gateway did not answer the handoff request.".into()),
    }
}

/// Requests the handoff and polls until it settles. `None` if the chat closed
/// or a newer handoff superseded this poller.
async fn drive_handoff(
    target: &HandoffTarget,
    token: u64,
    cx: &mut AsyncApp,
) -> Option<HandoffOutcome> {
    let sid = target.session_id.as_str();
    let executor = cx.background_executor().clone();
    if !is_current_handoff(sid, token, cx) {
        return None;
    }
    let reply = on_client(cx, |c| c.handoff_request(target))??;
    let queued = reply_within(reply, HANDOFF_DEADLINE, cx).await;
    if !is_current_handoff(sid, token, cx) {
        return None;
    }
    if let Err(error) = queued {
        return Some(HandoffOutcome::Failed(error));
    }
    let deadline = executor.now() + HANDOFF_DEADLINE;
    while executor.now() < deadline {
        executor.timer(HANDOFF_POLL_INTERVAL).await;
        if !is_current_handoff(sid, token, cx) {
            return None;
        }
        let reply = on_client(cx, |c| c.handoff_state(target))??;
        let left = deadline.saturating_duration_since(executor.now());
        let polled = reply_within(reply, left, cx).await;
        if !is_current_handoff(sid, token, cx) {
            return None;
        }
        // A failed read proves nothing about the handoff; keep polling.
        if let Ok(state) = polled
            && let Some(outcome) = handoff_progress(&state, &target.platform)
        {
            return (outcome != HandoffOutcome::Superseded).then_some(outcome);
        }
    }
    if !is_current_handoff(sid, token, cx) {
        return None;
    }
    let error = strings::DESKTOP_HANDOFF_TIMED_OUT;
    let reply = on_client(cx, |c| c.handoff_fail(target, error))??;
    let cleanup = reply_within(reply, LIVE_TURN_PROBE_TIMEOUT, cx).await.ok();
    if !is_current_handoff(sid, token, cx)
        || cleanup
            .as_ref()
            .is_some_and(|v| !handoff_platform_matches(v, &target.platform))
    {
        return None;
    }
    Some(handoff_timeout_outcome(cleanup.as_ref()))
}

impl WingsWorkspace {
    /// Runs each handoff accepted by `/handoff` and reports how it ended.
    pub fn start_handoffs(&mut self, targets: Vec<HandoffTarget>, cx: &mut Context<Self>) {
        for target in targets {
            let token = claim_handoff(&target.session_id, cx);
            cx.spawn(async move |weak, cx| {
                let outcome = drive_handoff(&target, token, cx).await;
                let timed_out = strings::DESKTOP_HANDOFF_TIMED_OUT;
                let applied = cx.update(|cx| {
                    let current = is_current_in_app(&target.session_id, token, cx);
                    release_handoff(&target.session_id, token, cx);
                    let outcome = outcome.filter(|_| current)?;
                    let ok = cx.has_global::<Pcg>().then(|| {
                        cx.update_global::<Pcg, _>(|g, _| {
                            g.0.finish_handoff(&target, &outcome, timed_out)
                        })
                    });
                    (ok == Some(true)).then_some(outcome)
                });
                let Some(outcome) = applied else {
                    return;
                };
                let _ = weak.update(cx, |ws, cx| {
                    match outcome {
                        HandoffOutcome::Completed => {
                            let to = &target.platform;
                            let title = format!("Handed off to {to}. Resume here anytime.");
                            ws.push_toast(&title, None, ToastTone::Success);
                        }
                        HandoffOutcome::TimedOut => {
                            ws.push_toast(timed_out, None, ToastTone::Danger);
                        }
                        // The chat already shows the gateway's reason.
                        HandoffOutcome::Failed(_) | HandoffOutcome::Superseded => {}
                    }
                    project_pinned(ws, cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Checks any turn that has gone silent, and arms a timer for the next one.
    pub fn sync_live_turns(&mut self, cx: &mut Context<Self>) {
        if !self.is_live_mode() || !cx.has_global::<Pcg>() {
            return;
        }
        crate::app_logos::sync(self, cx);
        crate::linked_chats::sync(self, cx);
        let now = cx.background_executor().now();
        let (due, wake) = cx.update_default_global::<LiveTurns, _>(|turns, cx| {
            let due = turns.watch.observe(&cx.global::<Pcg>().0, now);
            let wake = turns.watch.next_due().filter(|_| !turns.timer_armed);
            turns.timer_armed |= wake.is_some();
            (due, wake)
        });
        for probe in due {
            check_live_turn(probe, cx);
        }
        if let Some(wake) = wake {
            arm_live_turn_timer(wake.saturating_duration_since(now), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::globals::register_globals;
    use crate::workspace::ConnectionMode;
    use crate::{RuntimeOptions, install_test_guards};
    use gpui::{TestAppContext, WindowHandle};
    use serde_json::json;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use wings_protocol::api::{Command, Event};
    use wings_protocol::core::Phase;
    use wings_protocol::core::active_sessions::LIVE_TURN_SILENCE;
    use wings_protocol::core::handoff::Handoffs;

    type Rx = UnboundedReceiver<Command>;

    fn live(cx: &mut TestAppContext, busy: bool) -> (WindowHandle<WingsWorkspace>, Rx) {
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.id = "sess-1".into();
        client.tabs[0].chat.stored = "sess-1".into();
        client.tabs[0].chat.busy = busy;
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
            ws.connection_mode = ConnectionMode::Connected;
            ws.project_client_now(cx);
            ws
        });
        while rx.try_recv().is_ok() {}
        (win, rx)
    }

    /// Runs `/handoff telegram` the way the slash hook will.
    fn start(cx: &mut TestAppContext, win: &WindowHandle<WingsWorkspace>) {
        win.update(cx, |ws, _, cx| {
            let queue = Handoffs::default();
            cx.update_global::<Pcg, _>(|g, _| g.0.slash_handoff(&queue, "telegram"));
            ws.start_handoffs(queue.drain(), cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn advance(cx: &mut TestAppContext, by: Duration) {
        cx.executor().advance_clock(by);
        cx.run_until_parked();
    }

    /// The next RPC named `method`, skipping unrelated reads.
    fn take(rx: &mut Rx, method: &str) -> Option<(u64, Value)> {
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc {
                id,
                method: m,
                params,
            } = cmd
                && m == method
            {
                return Some((id, params));
            }
        }
        None
    }

    fn answer(cx: &mut TestAppContext, id: u64, result: Result<Value, String>) {
        cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
        });
        cx.run_until_parked();
    }

    fn last_row(cx: &mut TestAppContext) -> String {
        cx.update(|cx| {
            let rows = &cx.global::<Pcg>().0.tabs[0].chat.rows;
            rows.last().map(|r| r.text.clone()).unwrap_or_default()
        })
    }

    fn toasts(cx: &mut TestAppContext, win: &WindowHandle<WingsWorkspace>) -> Vec<String> {
        win.update(cx, |ws, _, _| {
            ws.shell.toasts.iter().map(|t| t.title.clone()).collect()
        })
        .unwrap()
    }

    #[gpui::test]
    fn handoff_polls_through_errors_until_completed(cx: &mut TestAppContext) {
        let (win, mut rx) = live(cx, false);
        start(cx, &win);
        let (id, params) = take(&mut rx, "handoff.request").expect("request");
        assert_eq!(params["platform"], "telegram");
        assert_eq!(params["session_id"], "sess-1");
        answer(cx, id, Ok(json!({"queued": true})));
        assert!(take(&mut rx, "handoff.state").is_none(), "waits first");

        for reply in [Err("flaky".to_owned()), Ok(json!({"state": "running"}))] {
            advance(cx, HANDOFF_POLL_INTERVAL);
            let (id, _) = take(&mut rx, "handoff.state").expect("poll");
            answer(cx, id, reply);
        }
        advance(cx, HANDOFF_POLL_INTERVAL);
        let (id, _) = take(&mut rx, "handoff.state").expect("poll");
        answer(cx, id, Ok(json!({"state": "completed"})));
        assert!(last_row(cx).contains("Handed off to telegram"));
        let want = "Handed off to telegram. Resume here anytime.";
        assert!(toasts(cx, &win).iter().any(|t| t == want));
        advance(cx, HANDOFF_DEADLINE);
        assert!(take(&mut rx, "handoff.state").is_none(), "polling stopped");
    }

    #[gpui::test]
    fn refused_handoff_shows_the_reason_in_chat(cx: &mut TestAppContext) {
        let (win, mut rx) = live(cx, false);
        start(cx, &win);
        let (id, _) = take(&mut rx, "handoff.request").expect("request");
        answer(cx, id, Err("no home channel configured".into()));
        assert_eq!(last_row(cx), "/handoff\nno home channel configured");
        assert!(toasts(cx, &win).is_empty());
        advance(cx, HANDOFF_DEADLINE);
        assert!(take(&mut rx, "handoff.state").is_none());
    }

    #[gpui::test]
    fn unanswered_handoff_is_failed_at_the_deadline(cx: &mut TestAppContext) {
        for (late_state, completed) in [("failed", false), ("completed", true)] {
            let (win, mut rx) = live(cx, false);
            start(cx, &win);
            let (id, _) = take(&mut rx, "handoff.request").expect("request");
            answer(cx, id, Ok(json!({"queued": true})));
            advance(cx, HANDOFF_POLL_INTERVAL);
            assert!(take(&mut rx, "handoff.state").is_some());
            // The poll itself hangs; the deadline still applies.
            advance(cx, HANDOFF_DEADLINE);
            let (id, params) = take(&mut rx, "handoff.fail").expect("cleanup");
            assert_eq!(params["error"], strings::DESKTOP_HANDOFF_TIMED_OUT);
            answer(
                cx,
                id,
                Ok(json!({"failed": !completed, "state": late_state})),
            );
            assert_eq!(last_row(cx).contains("Handed off to"), completed);
            let shown = toasts(cx, &win);
            let timed_out = strings::DESKTOP_HANDOFF_TIMED_OUT;
            assert_eq!(shown.iter().any(|t| t == timed_out), !completed);
        }
    }

    #[gpui::test]
    fn silent_turn_is_checked_and_reloaded_only_when_ended(cx: &mut TestAppContext) {
        let (win, mut rx) = live(cx, true);
        let sync = |cx: &mut TestAppContext| {
            win.update(cx, |ws, _, cx| ws.sync_live_turns(cx)).unwrap();
            cx.run_until_parked();
        };
        sync(cx);
        sync(cx);
        assert!(take(&mut rx, "session.active_list").is_none());

        advance(cx, LIVE_TURN_SILENCE);
        let (id, _) = take(&mut rx, "session.active_list").expect("check");
        assert!(take(&mut rx, "session.active_list").is_none(), "one check");
        let working = json!({"sessions": [{"id": "sess-1", "status": "working"}]});
        answer(cx, id, Ok(working));
        assert!(take(&mut rx, "session.resume").is_none());

        // No answer at all also leaves the turn alone, then asks again.
        advance(cx, LIVE_TURN_SILENCE);
        assert!(take(&mut rx, "session.active_list").is_some());
        advance(cx, LIVE_TURN_PROBE_TIMEOUT);
        assert!(take(&mut rx, "session.resume").is_none());

        advance(cx, LIVE_TURN_SILENCE);
        let (id, _) = take(&mut rx, "session.active_list").expect("check");
        answer(cx, id, Ok(json!({"sessions": []})));
        let (_, params) = take(&mut rx, "session.resume").expect("reload");
        assert_eq!(params["session_id"], "sess-1");
    }

    fn setup_two_tabs(cx: &mut TestAppContext, b_busy: bool) -> (WindowHandle<WingsWorkspace>, Rx) {
        use wings_protocol::core::Tab;
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        let mut a = Tab::new(10);
        (a.chat.id, a.chat.stored, a.draft) = ("sess-a".into(), "sess-a".into(), "draft-a".into());
        let mut b = Tab::new(20);
        (b.chat.id, b.chat.stored, b.draft) = ("sess-b".into(), "sess-b".into(), "draft-b".into());
        b.chat.busy = b_busy;
        client.tabs = vec![a, b];
        client.selected = 1;
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(Pcg(client));
        });
        let win_b = cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
            ws.connection_mode = ConnectionMode::Connected;
            ws.project_client_now(cx);
            ws.live.multi_window_pinned = true;
            ws
        });
        cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.selected = 0));
        while rx.try_recv().is_ok() {}
        (win_b, rx)
    }

    fn start_platform(cx: &mut TestAppContext, win: &WindowHandle<WingsWorkspace>, platform: &str) {
        let platform = platform.to_owned();
        win.update(cx, |ws, _, cx| {
            let queue = Handoffs::default();
            cx.update_global::<Pcg, _>(|g, _| g.0.slash_handoff(&queue, &platform));
            ws.start_handoffs(queue.drain(), cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn row_texts(cx: &mut TestAppContext, tab: usize) -> Vec<String> {
        cx.update(|cx| {
            cx.global::<Pcg>().0.tabs[tab]
                .chat
                .rows
                .iter()
                .map(|r| r.text.clone())
                .collect()
        })
    }

    fn drain_rpcs(rx: &mut Rx) -> Vec<(u64, String, Value)> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|cmd| match cmd {
                Command::Rpc { id, method, params } => Some((id, method, params)),
                _ => None,
            })
            .collect()
    }

    #[gpui::test]
    fn callbacks_keep_pinned_window_on_b_while_selection_stays_a(cx: &mut TestAppContext) {
        let (win_b, mut rx) = setup_two_tabs(cx, true);
        let target_b = HandoffTarget {
            view_id: 20,
            session_id: "sess-b".into(),
            platform: "telegram".into(),
        };
        win_b
            .update(cx, |ws, _, cx| ws.start_handoffs(vec![target_b], cx))
            .unwrap();
        cx.run_until_parked();

        // Handoff completion projects B without moving win_b to A or changing shared selection.
        let (id, _) = take(&mut rx, "handoff.request").unwrap();
        answer(cx, id, Ok(json!({"queued": true})));
        advance(cx, HANDOFF_POLL_INTERVAL);
        let (id, _) = take(&mut rx, "handoff.state").unwrap();
        answer(
            cx,
            id,
            Ok(json!({"state": "completed", "platform": "telegram"})),
        );
        win_b
            .read_with(cx, |ws, _| {
                assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-b"));
                assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(20));
            })
            .unwrap();
        assert_eq!(cx.update(|cx| cx.global::<Pcg>().0.selected), 0);
        assert!(row_texts(cx, 0).is_empty());
        assert_eq!(row_texts(cx, 1).len(), 1);

        // Silent-turn settlement also keeps win_b pinned on B and shared selection on A.
        win_b
            .update(cx, |ws, _, cx| ws.sync_live_turns(cx))
            .unwrap();
        cx.run_until_parked();
        advance(cx, LIVE_TURN_SILENCE);
        let (id, _) = take(&mut rx, "session.active_list").unwrap();
        answer(cx, id, Ok(json!({"sessions": []})));
        let (_, params) = take(&mut rx, "session.resume").unwrap();
        assert_eq!(params["session_id"], "sess-b");
        win_b
            .read_with(cx, |ws, _| {
                assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-b"));
                assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(20));
            })
            .unwrap();
        assert_eq!(cx.update(|cx| cx.global::<Pcg>().0.selected), 0);
    }

    #[gpui::test]
    fn closed_target_tab_suppresses_late_toast_and_projection(cx: &mut TestAppContext) {
        for timed_out_case in [false, true] {
            let (win, mut rx) = setup_two_tabs(cx, false);
            let target_b = HandoffTarget {
                view_id: 20,
                session_id: "sess-b".into(),
                platform: "telegram".into(),
            };
            win.update(cx, |ws, _, cx| {
                ws.live.multi_window_pinned = false;
                ws.project_client_now(cx);
                ws.start_handoffs(vec![target_b], cx);
            })
            .unwrap();
            cx.run_until_parked();

            let (id, _) = take(&mut rx, "handoff.request").unwrap();
            answer(cx, id, Ok(json!({"queued": true})));
            advance(cx, HANDOFF_POLL_INTERVAL);
            let (state_id, _) = take(&mut rx, "handoff.state").unwrap();

            let (reply_id, payload) = if timed_out_case {
                advance(cx, HANDOFF_DEADLINE);
                let (fail_id, _) = take(&mut rx, "handoff.fail").unwrap();
                (fail_id, json!({"failed": true, "state": "failed"}))
            } else {
                (
                    state_id,
                    json!({"state": "completed", "platform": "telegram"}),
                )
            };

            cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.tabs.pop()));
            win.update(cx, |ws, _, _| ws.live.last_timeline_rev = None)
                .unwrap();
            answer(cx, reply_id, Ok(payload));

            assert!(toasts(cx, &win).is_empty(), "timed_out={timed_out_case}");
            assert!(row_texts(cx, 0).is_empty(), "timed_out={timed_out_case}");
            let projected = win
                .read_with(cx, |ws, _| ws.live.last_timeline_rev.is_some())
                .unwrap();
            assert!(!projected, "timed_out={timed_out_case}");
        }
    }

    #[gpui::test]
    fn handoff_supersedes_older_platform_without_failing_newer(cx: &mut TestAppContext) {
        // Explicit conflicting platform from another client retires telegram silently.
        for reply in [
            json!({"state": "completed", "platform": " DISCORD "}),
            json!({"state": "running", "platform": "discord"}),
        ] {
            let (win, mut rx) = live(cx, false);
            start_platform(cx, &win, "telegram");
            let (id, _) = take(&mut rx, "handoff.request").unwrap();
            answer(cx, id, Ok(json!({"queued": true})));
            advance(cx, HANDOFF_POLL_INTERVAL);
            let (id, _) = take(&mut rx, "handoff.state").unwrap();
            answer(cx, id, Ok(reply));
            assert!(row_texts(cx, 0).is_empty());
            assert!(toasts(cx, &win).is_empty());
            advance(cx, HANDOFF_DEADLINE);
            let after = drain_rpcs(&mut rx);
            assert!(!after.iter().any(|(_, m, _)| m == "handoff.state"));
            assert!(!after.iter().any(|(_, m, _)| m == "handoff.fail"));
        }

        // Overlapping local pollers (even when replies omit platform): only discord completes,
        // and telegram never calls handoff.fail after its deadline passes.
        let (win, mut rx) = live(cx, false);
        start_platform(cx, &win, "telegram");
        let (tg_req, _) = take(&mut rx, "handoff.request").unwrap();
        answer(cx, tg_req, Ok(json!({"queued": true})));
        advance(cx, HANDOFF_POLL_INTERVAL);
        let (tg_state, _) = take(&mut rx, "handoff.state").unwrap();
        advance(cx, HANDOFF_DEADLINE - HANDOFF_POLL_INTERVAL * 2);

        start_platform(cx, &win, "discord");
        let (dc_req, params) = take(&mut rx, "handoff.request").unwrap();
        assert_eq!(params["platform"], "discord");
        answer(cx, dc_req, Ok(json!({"queued": true})));
        advance(cx, HANDOFF_POLL_INTERVAL * 3);
        let rpcs = drain_rpcs(&mut rx);
        assert!(!rpcs.iter().any(|(_, m, _)| m == "handoff.fail"));
        let dc_state = rpcs
            .iter()
            .find_map(|(id, m, _)| (m == "handoff.state").then_some(*id))
            .unwrap();
        answer(cx, tg_state, Ok(json!({"state": "completed"})));
        assert!(row_texts(cx, 0).is_empty());
        assert!(toasts(cx, &win).is_empty());

        answer(cx, dc_state, Ok(json!({"state": "completed"})));
        let rows = row_texts(cx, 0);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].contains("Handed off to discord"));
        assert_eq!(
            toasts(cx, &win),
            vec!["Handed off to discord. Resume here anytime."]
        );
    }

    #[gpui::test]
    fn closing_timer_owner_still_probes_and_reschedules_via_surviving_window(
        cx: &mut TestAppContext,
    ) {
        let (win_b, mut rx) = setup_two_tabs(cx, true);
        let win_a = cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
            ws.connection_mode = ConnectionMode::Connected;
            ws.project_client_now(cx);
            ws.live.multi_window_pinned = true;
            ws
        });
        while rx.try_recv().is_ok() {}

        // Window A arms the shared watch; window B sees it already armed; A closes.
        win_a
            .update(cx, |ws, _, cx| ws.sync_live_turns(cx))
            .unwrap();
        win_b
            .update(cx, |ws, _, cx| ws.sync_live_turns(cx))
            .unwrap();
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.global::<LiveTurns>().timer_armed));
        win_a.update(cx, |_, w, _| w.remove_window()).unwrap();
        cx.run_until_parked();

        // Deadline fires and dispatches one probe via surviving window B without manual sync.
        advance(cx, LIVE_TURN_SILENCE);
        let (id, _) = take(&mut rx, "session.active_list").unwrap();
        assert!(take(&mut rx, "session.active_list").is_none());

        // Answering working reschedules the next probe and keeps running after A is gone.
        answer(
            cx,
            id,
            Ok(json!({"sessions": [{"id": "sess-b", "status": "working"}]})),
        );
        advance(cx, LIVE_TURN_SILENCE);
        let (id, _) = take(&mut rx, "session.active_list").unwrap();
        answer(cx, id, Ok(json!({"sessions": []})));
        let (_, params) = take(&mut rx, "session.resume").unwrap();
        assert_eq!(params["session_id"], "sess-b");
        win_b
            .read_with(cx, |ws, _| {
                assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-b"));
                assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(20));
            })
            .unwrap();
        assert_eq!(cx.update(|cx| cx.global::<Pcg>().0.selected), 0);
    }
}
