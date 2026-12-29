//! Single app-owned runtime wake pump fanning drained protocol events to every live workspace.
use async_channel::Receiver;
use gpui::{App, BorrowAppContext, Context, Global, Window, WindowHandle};
use wings_protocol::api::Event;
use wings_protocol::core::Phase;

use crate::agent_requests;
use crate::globals::{ProtocolClientGlobal as Pcg, RuntimeGlobal};
use crate::live_client::helpers::{focus_view_guard, merge_left_phase, restore_view_guard};
use crate::live_client::stream_gate;
use crate::live_project::cache;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::browser_pane::view::agent_preview;

/// Tracks the single app-scoped task awaiting [`crate::runtime::RuntimeHandle::ready`].
#[derive(Default)]
pub(crate) struct LivePumpGlobal {
    pub(crate) started: bool,
    ready: Option<Receiver<()>>,
    generation: u64,
    /// What the last batch held.
    batch: stream_gate::Batch,
    pub(super) plain: bool,
    sampled: bool,
    /// Read-aloud is app-wide. None until a full fan-out has refreshed the composer mirrors.
    pub(super) auto_speak: Option<bool>,
}

impl Global for LivePumpGlobal {}

/// Spawns the app-owned wake pump once per active [`RuntimeGlobal`] handle.
///
/// The task is attached to the GPUI [`App`] (never a single window's weak handle),
/// so closing one workspace window cannot consume or strand a wakeup meant for
/// surviving windows.
pub(crate) fn ensure_started(cx: &mut App) {
    let Some(ready) = cx
        .try_global::<RuntimeGlobal>()
        .and_then(|rt| rt.handle().map(|h| h.ready().clone()))
    else {
        return;
    };
    if !cx.has_global::<Pcg>() {
        return;
    }
    let already_running = cx.try_global::<LivePumpGlobal>().is_some_and(|g| {
        g.started
            && g.ready
                .as_ref()
                .is_some_and(|prev| prev.same_channel(&ready))
    });
    if already_running {
        return;
    }
    let gen_id = cx
        .try_global::<LivePumpGlobal>()
        .map_or(1, |g| g.generation.wrapping_add(1));
    cx.set_global(LivePumpGlobal {
        started: true,
        ready: Some(ready.clone()),
        generation: gen_id,
        batch: Default::default(),
        plain: false,
        sampled: false,
        auto_speak: None,
    });
    let pump_ready = ready;
    cx.spawn(async move |cx| {
        while pump_ready.recv().await.is_ok() {
            let mut streamed = false;
            let keep_going = cx.update(|cx| {
                let current = cx
                    .try_global::<LivePumpGlobal>()
                    .is_some_and(|g| g.started && g.generation == gen_id);
                if !current {
                    return false;
                }
                let same_rt = cx
                    .try_global::<RuntimeGlobal>()
                    .and_then(|rt| rt.handle())
                    .is_some_and(|h| h.ready().same_channel(&pump_ready));
                if !same_rt {
                    return false;
                }
                pump_once(cx);
                streamed = cx.global::<LivePumpGlobal>().batch.has_text();
                true
            });
            if !keep_going {
                break;
            }
            if streamed {
                cx.background_executor().timer(stream_gate::FRAME).await;
            }
        }
        cx.update(|cx| {
            if cx
                .try_global::<LivePumpGlobal>()
                .is_some_and(|g| g.generation == gen_id)
            {
                cx.update_global::<LivePumpGlobal, _>(|g, _| {
                    g.started = false;
                    g.ready = None;
                });
            }
        });
    })
    .detach();
}

fn is_answer(event: &Event) -> bool {
    match event {
        Event::Agent { event, .. } => is_answer(event),
        _ => matches!(event, Event::Result { .. }),
    }
}

/// Drains queued events from [`RuntimeGlobal`] once into [`Pcg`].
///
/// Returns `Some((news, collapsed_left_phase, has_runtime))` when both
/// [`RuntimeGlobal`] and [`Pcg`] are registered.
pub(crate) fn drain_into_client(cx: &mut App) -> Option<(bool, Option<Phase>, bool)> {
    if !cx.has_global::<RuntimeGlobal>() || !cx.has_global::<Pcg>() {
        return None;
    }
    let mut drained = Vec::new();
    let has_rt = if let Some(rt) = cx.try_global::<RuntimeGlobal>().and_then(|g| g.handle()) {
        rt.drain(|ev| drained.push(ev));
        true
    } else {
        false
    };
    // Preserve collapsed non-Online -> Online transitions, including Setup/Lost teardown.
    let had_events = !drained.is_empty();
    let batch = stream_gate::Batch::of(&drained);
    let plain = batch == stream_gate::Batch::Text && stream_gate::only_prose(&drained, cx);
    let sampled = stream_gate::sampled_prose(&drained, cx);
    let pump = cx.default_global::<LivePumpGlobal>();
    (pump.batch, pump.plain, pump.sampled) = (batch, plain, sampled);
    #[cfg(test)]
    hidden_stream_tests::record_drain(drained.len());
    crate::plugin_host::forward_events(&drained, cx);
    let mut news = false;
    let left = had_events
        .then(|| {
            cx.update_global::<Pcg, _>(|g, _| {
                let mut left = merge_left_phase(None, g.0.phase);
                let before = (g.0.phase, g.0.unsent_rev());
                for e in drained {
                    // Only an answer that says itself that it changed nothing is no news. Any
                    // other event can end such a request on its way.
                    let answer = is_answer(&e);
                    g.0.take_idle_replies();
                    g.0.event(e);
                    news |= !answer || g.0.take_idle_replies() == 0;
                    left = merge_left_phase(left, g.0.phase);
                }
                news |= g.0.advance_sends() || before != (g.0.phase, g.0.unsent_rev());
                crate::upstream::library_index::set_reply_running(
                    g.0.tabs.iter().any(|t| t.chat.busy) || g.0.has_remote_busy_session(),
                );
                left.filter(|_| g.0.phase == Phase::Online)
            })
        })
        .flatten();
    if had_events && !news {
        let pump = cx.global_mut::<LivePumpGlobal>();
        (pump.batch, pump.plain, pump.sampled) = Default::default();
    }
    if news {
        crate::unsent_glue::touch(cx);
    }
    Some((news, left, has_rt))
}

pub(super) fn pin_window_view(
    ws: &WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> Option<u64> {
    if !ws.is_live_mode()
        || (!ws.live.multi_window_pinned && !crate::hud::owns(cx))
        || !cx.has_global::<Pcg>()
    {
        return None;
    }
    let vid = ws
        .live
        .last_timeline_rev
        .map(|(v, _, _)| v)
        .or_else(|| crate::workspace::draft_store::displayed_view_id(ws))?;
    cx.update_global::<Pcg, _>(|g, _| focus_view_guard(&mut g.0, vid))
        .and_then(|(_, prev)| prev)
}

pub(super) fn restore_window_view(saved: Option<u64>, cx: &mut Context<WingsWorkspace>) {
    if saved.is_some() && cx.has_global::<Pcg>() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, saved));
    }
}

/// Re-projects `ws` against its own displayed `view_id` when multi-window pinned,
/// restoring `Pcg::selected` (and slot) afterward.
pub(crate) fn sync_for_window(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
    poll: bool,
) {
    let saved = pin_window_view(ws, cx);
    ws.sync_from_client_inner(window, cx, poll);
    crate::resume_last::on_sync(ws, window, cx);
    crate::bootstrap::start_marks::arrived(cx);
    crate::network_glue::note_connected(cx);
    crate::live_client::sync::project_reads::load_open_folders(ws, window, cx);
    restore_window_view(saved, cx);
}

/// Applies an already-drained batch to a single workspace window and returns
/// whether per-window housekeeping observed new changes.
pub(crate) fn apply_drained(
    ws: &mut WingsWorkspace,
    had_events: bool,
    left: Option<Phase>,
    has_rt: bool,
    multi: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return false;
    }
    if had_events && ws.live.splits.is_some() {
        crate::workspace::chat_host::sync(ws, cx);
    }
    if multi {
        ws.live.multi_window_pinned = true;
    }
    // An empty worker wake still polls below. It must not erase a pending quiet tail
    // when the poll finds no changes and therefore doesn't project anything.
    if let Some(left) = left {
        ws.record_collapsed_drop(left, has_rt);
    } else if had_events && stream_gate::gather(ws, window, cx) {
        return false;
    }
    take_over(ws, had_events, window, cx)
}

/// Brings `ws` to where the client is.
pub(super) fn take_over(
    ws: &mut WingsWorkspace,
    had_events: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let saved = pin_window_view(ws, cx);
    let tp_only = ws.live.stream.take_due_tool_progress();
    if tp_only && super::tool_progress::try_apply_in_place(ws, cx) {
        ws.live.stream.cancel();
        restore_window_view(saved, cx);
        return false;
    }
    let hk_dirty = ws.poll_live_housekeeping(window, cx);
    let should_sync = {
        let c = &cx.global::<Pcg>().0;
        let prof = &ws.workspace.active_profile;
        cache::should_sync_receive(&mut ws.live, prof, c, had_events, hk_dirty)
    };
    let continuing =
        had_events && !hk_dirty && ws.live.stream.continuing(ws.live.last_timeline_rev);
    if should_sync && (hk_dirty || !stream_gate::can_wait(ws, window, cx)) {
        ws.live.stream.cancel();
        if continuing {
            ws.live.stream.offscreen =
                crate::workspace::cached_panes::Offscreen::check(ws, window, cx).filter(|_| {
                    // Focus may have cleared the hit map since the usage paint. Check
                    // mounted blocks only for this extra continuation, never the history.
                    ws.live.stream.after_sample.is_none()
                        || ws
                            .workspace
                            .transcript
                            .selection
                            .first_line(ws.transcript_scroll.bounds())
                            .is_some()
                });
        }
        ws.sync_from_client_inner(window, cx, false);
        ws.live.stream.offscreen = None;
        crate::resume_last::on_sync(ws, window, cx);
        crate::bootstrap::start_marks::arrived(cx);
        crate::network_glue::note_connected(cx);
        crate::live_client::sync::project_reads::load_open_folders(ws, window, cx);
    }
    restore_window_view(saved, cx);
    hk_dirty
}

/// Drains `RuntimeGlobal` once and updates every live [`WingsWorkspace`] window,
/// skipping closed window handles without losing wakes or breaking the loop.
pub(crate) fn pump_once(cx: &mut App) {
    let Some((had_events, left, has_rt)) = drain_into_client(cx) else {
        return;
    };
    let handles: Vec<WindowHandle<WingsWorkspace>> = cx
        .windows()
        .into_iter()
        .filter_map(|h| h.downcast::<WingsWorkspace>())
        .collect();
    let mut live = 0;
    let mut speaking = false;
    for handle in &handles {
        match handle.read(cx) {
            Ok(ws) => {
                live += usize::from(ws.is_live_mode());
                speaking |= ws.workspace.composer.speak_replies;
            }
            Err(_) => speaking = true,
        }
    }
    let multi = live > 1;
    let events = agent_preview::take(cx);
    let requests = agent_requests::take(cx);
    let asked = crate::device_consent::refresh(cx);
    let mut dirty = had_events | asked;
    let batch = match cx.global::<LivePumpGlobal>().batch {
        // A permission question is never held back with streamed text.
        _ if asked => stream_gate::Batch::Mixed,
        batch => batch,
    };
    if had_events {
        let pump = cx.global_mut::<LivePumpGlobal>();
        if batch == stream_gate::Batch::Mixed || pump.auto_speak.is_some() {
            pump.auto_speak = Some(speaking);
        }
        crate::native_glue::sync_keep_awake(cx);
    }
    for handle in &handles {
        let _ = handle.update(cx, |ws, window, cx| {
            // A usage sample must still draw. Let just the next ordinary delta
            // recheck clipping without changing the text run or its deadlines.
            let resume = !multi
                && !asked
                && left.is_none()
                && window.is_visible()
                && !window.is_a11y_active()
                && cx.global::<LivePumpGlobal>().sampled
                && ws.live.stream.continuing(ws.live.last_timeline_rev);
            ws.live.stream.batch = batch;
            let changed = apply_drained(ws, dirty, left, has_rt, multi, window, cx);
            dirty |= changed;
            ws.live.stream.after_sample = if resume && !changed {
                ws.live.last_timeline_rev
            } else {
                None
            };
            if ws.is_live_mode() {
                agent_preview::apply(ws, &events, window, cx);
            }
        });
    }
    crate::provider_setup::on_wake(&events, left.is_some(), &handles, cx);
    agent_requests::run(requests, &handles, cx);
}

#[cfg(test)]
#[path = "hidden_stream_tests.rs"]
mod hidden_stream_tests;

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use gpui::BorrowAppContext;
    use serde_json::json;
    use tokio::sync::mpsc::unbounded_channel;
    use wings_platform::services;
    use wings_protocol::api::{Command, Connection, Event};
    use wings_protocol::core::Phase;

    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::runtime::{Inbox, RuntimeHandle, Wake};
    use crate::workspace::ConnectionMode;
    use crate::{RuntimeOptions, install_test_guards};

    pub(super) fn synthetic_runtime() -> (
        RuntimeHandle,
        tokio::sync::mpsc::UnboundedReceiver<Command>,
        mpsc::Sender<Event>,
        Wake,
    ) {
        let (wire_tx, wire_rx) = unbounded_channel();
        let (events_tx, events_rx) = mpsc::channel();
        let (dummy_tx, _dummy_rx) = unbounded_channel();
        let (_dummy_ev_tx, dummy_ev_rx) = mpsc::channel();
        let (_, _, broker) = services::Signal::default().wrap((dummy_tx, dummy_ev_rx), || {});
        let (inbox, ready_rx) = Inbox::from_channel(events_rx);
        let wake = inbox.wake.clone();
        let handle = RuntimeHandle::from_parts(wire_tx, inbox, ready_rx, broker);
        (handle, wire_rx, events_tx, wake)
    }

    #[gpui::test]
    fn single_app_pump_fans_out_and_survives_closing_window(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let (rt, mut wire_rx, events_tx, wake) = synthetic_runtime();
        let ready = rt.ready().clone();
        let opts = RuntimeOptions {
            fixture_mode: true,
            ..RuntimeOptions::default()
        };
        cx.update(|cx| register_globals(cx, opts.clone(), Some(rt)));

        let open_live = |cx: &mut gpui::TestAppContext| {
            let o = opts.clone();
            cx.add_window(|w, cx| {
                let mut ws = WingsWorkspace::from_loaded(
                    LoadedWorkspace::empty(None),
                    ConnectionMode::Disconnected,
                    o,
                    cx,
                );
                ws.start_live_pump(w, cx);
                ws
            })
        };

        let w1 = open_live(cx);
        let rx_count_after_one = ready.receiver_count();
        let w2 = open_live(cx);
        // Opening a second window must not spawn a competing receiver on the wake channel.
        assert_eq!(ready.receiver_count(), rx_count_after_one);
        assert!(cx.update(|cx| cx.global::<LivePumpGlobal>().started));

        // Transition online via a single wake: both live windows observe Connected.
        cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.connect(Connection {
                    url: "http://127.0.0.1:18649".into(),
                    token: "tok-syn".into(),
                    ..Default::default()
                });
            });
        });
        while wire_rx.try_recv().is_ok() {}
        events_tx.send(Event::Connecting("dial".into())).unwrap();
        events_tx.send(Event::Connected).unwrap();
        wake.signal();
        cx.run_until_parked();

        assert_eq!(
            w1.read_with(cx, |ws, _| ws.connection_mode).unwrap(),
            ConnectionMode::Connected
        );
        assert_eq!(
            w2.read_with(cx, |ws, _| ws.connection_mode).unwrap(),
            ConnectionMode::Connected
        );

        // One wake hands a live event to every window showing its chat.
        cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                let index = g.0.selected;
                g.0.tabs[index].chat.id = "s1".into();
            });
        });
        for w in [&w1, &w2] {
            w.update(cx, |ws, _, _| ws.shell.sidebar_open = false)
                .unwrap();
        }
        let reveal = json!({"type": "pane.reveal", "session_id": "s1",
            "payload": {"pane": "sessions"}});
        events_tx
            .send(Event::Notification {
                method: "event".into(),
                params: reveal,
            })
            .unwrap();
        wake.signal();
        cx.run_until_parked();
        for w in [&w1, &w2] {
            assert!(w.read_with(cx, |ws, _| ws.shell.sidebar_open).unwrap());
        }

        // Close window 2 while a lone reply is queued and signaled: window 1 still drains it.
        let reply_rx = cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.agent_rpc(None, "health.ping", json!({})))
        });
        let rpc_id = std::iter::from_fn(|| wire_rx.try_recv().ok())
            .find_map(|c| match c {
                Command::Rpc { id, method, .. } if method == "health.ping" => Some(id),
                _ => None,
            })
            .expect("health.ping rpc");
        w2.update(cx, |_, w, _| w.remove_window()).unwrap();
        events_tx
            .send(Event::Result {
                id: rpc_id,
                result: Ok(json!({ "ok": true })),
            })
            .unwrap();
        events_tx
            .send(Event::Disconnected("server-restart".into()))
            .unwrap();
        wake.signal();
        cx.run_until_parked();

        assert_eq!(reply_rx.try_recv().unwrap().unwrap(), json!({ "ok": true }));
        assert_eq!(
            w1.read_with(cx, |ws, _| ws.connection_mode).unwrap(),
            ConnectionMode::Disconnected
        );
        assert_eq!(cx.update(|cx| cx.global::<Pcg>().0.phase), Phase::Lost);

        // Closing the originating window 1 after opening window 3 also keeps pumping.
        let w3 = open_live(cx);
        w1.update(cx, |_, w, _| w.remove_window()).unwrap();
        cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.force_reconnect()));
        while wire_rx.try_recv().is_ok() {}
        events_tx.send(Event::Connecting("redial".into())).unwrap();
        events_tx.send(Event::Connected).unwrap();
        wake.signal();
        cx.run_until_parked();
        assert_eq!(
            w3.read_with(cx, |ws, _| ws.connection_mode).unwrap(),
            ConnectionMode::Connected
        );

        drop(wake);
        cx.update(|cx| cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown()));
        cx.run_until_parked();
        assert!(!cx.update(|cx| cx.global::<LivePumpGlobal>().started));
    }

    fn setup_pinned_b(
        cx: &mut gpui::TestAppContext,
    ) -> (
        WindowHandle<WingsWorkspace>,
        tokio::sync::mpsc::UnboundedReceiver<Command>,
    ) {
        use wings_protocol::core::{Client, Tab};
        install_test_guards();
        let (tx, rx) = unbounded_channel();
        let opts = RuntimeOptions {
            fixture_mode: true,
            ..RuntimeOptions::default()
        };
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            let mut client = Client::new(tx);
            client.phase = Phase::Online;
            let mut a = Tab::new(10);
            (a.chat.stored, a.chat.id, a.draft) =
                ("sess-a".into(), "sess-a".into(), "draft-a".into());
            a.chat.cwd = Some("/workspace-A".into());
            let mut b = Tab::new(20);
            (b.chat.stored, b.chat.id, b.draft) =
                ("sess-b".into(), "sess-b".into(), "draft-b".into());
            b.chat.cwd = Some("/workspace-B".into());
            client.tabs = vec![a, b];
            client.selected = 1;
            cx.set_global(Pcg(client));
        });
        let win_b = cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts,
                cx,
            );
            ws.sync_live_after(w, cx);
            ws.live.multi_window_pinned = true;
            ws
        });
        cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.selected = 0));
        (win_b, rx)
    }

    #[gpui::test]
    fn version_and_sidecar_callbacks_keep_pinned_window_on_b(cx: &mut gpui::TestAppContext) {
        use crate::workspace::draft_store::displayed_view_id;
        let (win_b, mut wire_rx) = setup_pinned_b(cx);
        win_b
            .update(cx, |ws, w, cx| {
                let epoch = ws.live.connection_generation;
                ws.live.server_version_in_flight = true;
                ws.finish_server_version(epoch, Some("1.2.3".into()), w, cx);
                ws.sync_live_draft(cx);
                assert!(!ws.live.server_version_in_flight);
                assert_eq!(ws.live.server_version.as_deref(), Some("1.2.3"));
                assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(20));
                assert_eq!(displayed_view_id(ws), Some(20));
                assert_eq!(ws.workspace.composer.text, "draft-b");
                assert_eq!(ws.shell.status_bar.cwd.as_deref(), Some("/workspace-B"));

                while let Ok(cmd) = wire_rx.try_recv() {
                    if let Command::Rpc { id, method, .. } = cmd
                        && method == "projects.tree"
                    {
                        cx.update_global::<Pcg, _>(|g, _| {
                            g.0.event(Event::Result {
                                id,
                                result: Ok(json!({ "projects": [] })),
                            });
                        });
                    }
                }
            })
            .unwrap();
        cx.run_until_parked();
        win_b
            .update(cx, |ws, w, cx| {
                ws.refresh_profile_sidecars("default", w, cx);
            })
            .unwrap();
        assert_eq!(cx.update(|cx| cx.global::<Pcg>().0.selected), 0);
        let rpc_id = std::iter::from_fn(|| wire_rx.try_recv().ok())
            .find_map(|c| match c {
                Command::Rpc { id, method, .. } if method == "projects.tree" => Some(id),
                _ => None,
            })
            .unwrap();
        cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id: rpc_id,
                    result: Ok(json!({ "projects": [] })),
                });
            });
        });
        cx.run_until_parked();
        win_b
            .update(cx, |ws, _, cx| {
                ws.sync_live_draft(cx);
                assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(20));
                assert_eq!(ws.workspace.composer.text, "draft-b");
            })
            .unwrap();
        assert_eq!(cx.update(|cx| cx.global::<Pcg>().0.selected), 0);
    }

    #[gpui::test]
    fn idle_housekeeping_keeps_pinned_window_cwd(cx: &mut gpui::TestAppContext) {
        let (win_b, _wire_rx) = setup_pinned_b(cx);
        win_b
            .update(cx, |ws, w, cx| {
                ws.shell.status_bar.cwd = Some("/stale".into());
                assert!(!ws.poll_live_housekeeping(w, cx));
                assert_eq!(ws.shell.status_bar.cwd.as_deref(), Some("/workspace-B"));
                assert_eq!(ws.live.last_status_view.map(|(v, _)| v), Some(20));
                assert_eq!(cx.global::<Pcg>().0.selected, 0);

                ws.shell.status_bar.cwd = Some("/stale".into());
                assert!(!apply_drained(ws, false, None, false, true, w, cx));
                assert_eq!(ws.shell.status_bar.cwd.as_deref(), Some("/workspace-B"));
                assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(20));
                assert_eq!(cx.global::<Pcg>().0.selected, 0);

                ws.shell.status_bar.cwd = Some("/stale".into());
                ws.sync_status_bar(cx);
                assert_eq!(ws.shell.status_bar.cwd.as_deref(), Some("/workspace-B"));
                assert_eq!(cx.global::<Pcg>().0.selected, 0);
            })
            .unwrap();
    }
}
