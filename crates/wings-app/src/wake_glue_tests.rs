use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::live_client::direct_conn;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Phase;

type Rx = UnboundedReceiver<Command>;

fn open(cx: &mut TestAppContext) -> (WindowHandle<Ws>, VisualTestContext, Rx) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, mut rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.connect(direct_conn(
            "http://127.0.0.1:9".into(),
            "tok-secret-42".into(),
        ));
        client.phase = Phase::Online;
        cx.set_global(Pcg(client));
    });
    while rx.try_recv().is_ok() {}
    let base = LoadedWorkspace::empty(None);
    let win = cx.add_window(|_, cx| Ws::from_loaded(base, ConnectionMode::Connected, opts, cx));
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

fn wake_call(rx: &mut Rx) -> Option<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok()).find_map(|c| match c {
        Command::Rpc { id, method, params } if method.starts_with("wake.") => {
            Some((id, method, params))
        }
        _ => None,
    })
}

/// Answers the next `wake.*` call, which must be `method`, and returns its params.
fn answer(vcx: &mut VisualTestContext, rx: &mut Rx, method: &str, body: Value) -> Value {
    vcx.run_until_parked();
    let (id, got, params) = wake_call(rx).expect(method);
    assert_eq!(got, method);
    vcx.update(|_, cx| {
        let result = Ok(body);
        client(cx, |c| c.event(Event::Result { id, result }));
    });
    vcx.run_until_parked();
    params
}

fn status(enabled: bool, capture: &str) -> Value {
    json!({"listening": false, "available": true, "enabled": enabled, "capture": capture})
}

fn toggle(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) {
    win.update(vcx, |ws, _, cx| toggle_wake_word(ws, cx))
        .unwrap();
}

/// The composer flag and the newest toast message, clearing toasts.
fn shown(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) -> (bool, Option<String>) {
    win.update(vcx, |ws, _, _| {
        let msg = ws.shell.toasts.last().and_then(|t| t.message.clone());
        ws.shell.toasts.clear();
        (ws.workspace.composer.wake_word_enabled, msg)
    })
    .unwrap()
}

fn listen(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, rx: &mut Rx) {
    toggle(win, vcx);
    answer(vcx, rx, "wake.status", status(false, "local"));
    let started = json!({"started": true, "capture": "local", "enabled_persisted": true});
    let params = answer(vcx, rx, "wake.start", started);
    assert_eq!(
        (&params["persist"], &params["surface"]),
        (&json!(true), &json!("gui"))
    );
}

#[gpui::test]
fn toggle_follows_gateway_replies_and_ignores_double_clicks(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    listen(win, &mut vcx, &mut rx);
    assert_eq!(shown(win, &mut vcx), (true, None));

    toggle(win, &mut vcx);
    toggle(win, &mut vcx);
    let body = json!({"stopped": true, "disabled_persisted": true, "reason": null});
    let params = answer(&mut vcx, &mut rx, "wake.stop", body);
    assert_eq!(params["persist"], true);
    assert_eq!(shown(win, &mut vcx), (false, None));
    assert!(wake_call(&mut rx).is_none());
}

#[gpui::test]
fn refusals_explain_themselves_and_never_leave_the_setting_on(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    // The gateway wants this computer's microphone: refused before anything is saved.
    toggle(win, &mut vcx);
    answer(&mut vcx, &mut rx, "wake.status", status(false, "client"));
    assert_eq!(
        shown(win, &mut vcx),
        (false, Some(CLIENT_CAPTURE_MSG.into()))
    );
    assert!(wake_call(&mut rx).is_none());

    // The mode changed between the two calls: the start is undone, including the saved setting.
    toggle(win, &mut vcx);
    answer(&mut vcx, &mut rx, "wake.status", status(false, "local"));
    let body = json!({"started": true, "capture": "client", "enabled_persisted": true});
    answer(&mut vcx, &mut rx, "wake.start", body);
    let (_, method, params) = wake_call(&mut rx).unwrap();
    assert_eq!(
        (method.as_str(), &params["persist"]),
        ("wake.stop", &json!(true))
    );
    assert_eq!(shown(win, &mut vcx).1.as_deref(), Some(CLIENT_CAPTURE_MSG));

    toggle(win, &mut vcx);
    answer(&mut vcx, &mut rx, "wake.status", status(true, "local"));
    let body = json!({"started": false, "reason": "owned", "owner_surface": "tui"});
    answer(&mut vcx, &mut rx, "wake.start", body);
    let want = "Another surface owns the listener".to_owned();
    assert_eq!(shown(win, &mut vcx), (false, Some(want)));

    toggle(win, &mut vcx);
    let body =
        json!({"listening": false, "available": false, "enabled": false, "hint": "No engine"});
    answer(&mut vcx, &mut rx, "wake.status", body);
    assert_eq!(shown(win, &mut vcx), (false, Some("No engine".into())));

    toggle(win, &mut vcx);
    vcx.run_until_parked();
    vcx.executor()
        .advance_clock(TOGGLE_TIMEOUT + Duration::from_secs(1));
    vcx.run_until_parked();
    assert_eq!(shown(win, &mut vcx), (false, Some(TIMEOUT_MSG.into())));
    assert_eq!(reason_text(Some("new_code"), None), "new_code");
}

#[gpui::test]
fn fixture_and_offline_toggles_send_nothing(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    for (mode, want) in [
        (ConnectionMode::Fixture, None),
        (ConnectionMode::Disconnected, Some(OFFLINE_MSG.to_owned())),
    ] {
        win.update(&mut vcx, |ws, _, cx| {
            ws.connection_mode = mode;
            toggle_wake_word(ws, cx);
            assert_eq!(ws.shell.toasts[0].tone, ToastTone::Neutral);
        })
        .unwrap();
        assert_eq!(shown(win, &mut vcx), (false, want));
    }
    assert!(wake_call(&mut rx).is_none());
}

#[gpui::test]
fn saved_setting_arms_once_per_connection_without_saving_again(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    let probe = |vcx: &mut VisualTestContext| {
        win.update(vcx, |ws, _, cx| arm_if_enabled(ws, cx)).unwrap();
    };
    probe(&mut vcx);
    answer(&mut vcx, &mut rx, "wake.status", status(false, "local"));
    probe(&mut vcx);
    // A setting that is off stays off, silently, and is not asked about again.
    assert_eq!(shown(win, &mut vcx), (false, None));
    assert!(wake_call(&mut rx).is_none());
    win.update(&mut vcx, |ws, _, _| ws.live.connection_generation += 1)
        .unwrap();
    probe(&mut vcx);
    answer(&mut vcx, &mut rx, "wake.status", status(true, "local"));
    let body = json!({"started": true, "capture": "local"});
    let params = answer(&mut vcx, &mut rx, "wake.start", body);
    assert!(params.get("persist").is_none());
    assert_eq!(shown(win, &mut vcx), (true, None));

    // Losing the listener's socket turns the toggle off at the next sync.
    win.update(&mut vcx, |ws, _, cx| {
        client(cx, |c| c.phase = Phase::Lost);
        on_sync(ws, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(shown(win, &mut vcx), (false, None));
}

#[gpui::test]
fn recording_pauses_and_resumes_the_listener(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    win.update(&mut vcx, |_, _, cx| pause_for_voice(cx))
        .unwrap();
    assert!(wake_call(&mut rx).is_none());
    listen(win, &mut vcx, &mut rx);
    win.update(&mut vcx, |ws, _, cx| {
        pause_for_voice(cx);
        pause_for_voice(cx);
        // Still transcribing: the microphone hand-back waits.
        ws.workspace.composer.transcribing = true;
        resume_after_voice(ws, cx);
    })
    .unwrap();
    answer(&mut vcx, &mut rx, "wake.pause", json!({"paused": true}));
    assert!(wake_call(&mut rx).is_none());
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.transcribing = false;
        resume_after_voice(ws, cx);
        resume_after_voice(ws, cx);
    })
    .unwrap();
    // The gateway lost the listener meanwhile, so it is armed again.
    let body = json!({"resumed": false, "reason": "not_owner"});
    answer(&mut vcx, &mut rx, "wake.resume", body);
    answer(&mut vcx, &mut rx, "wake.status", status(true, "local"));
    answer(&mut vcx, &mut rx, "wake.start", json!({"started": true}));
    assert_eq!(shown(win, &mut vcx), (true, None));
    assert!(wake_call(&mut rx).is_none());
}

#[gpui::test]
fn detection_opens_a_chat_tries_voice_and_resumes_when_it_cannot_record(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    listen(win, &mut vcx, &mut rx);
    let tabs = vcx.update(|_, cx| client(cx, |c| c.tabs.len()));
    win.update(&mut vcx, |ws, _, cx| {
        let conn = direct_conn("http://127.0.0.1:9".into(), "tok-secret-42".into());
        ws.secondary.upstream().set_connection(Some(conn));
        client(cx, |c| {
            c.tabs[0].chat.stored = "saved".into();
            let payload =
                json!({"phrase": "hey hermes", "profile": null, "start_new_session": true});
            c.wake_word_event(
                "event",
                &json!({"type": "wake.detected", "payload": payload}),
            );
        });
        on_sync(ws, cx);
    })
    .unwrap();
    // Test guards deny the microphone and voice input says so, so the listener gets it back.
    answer(&mut vcx, &mut rx, "wake.resume", json!({"resumed": true}));
    assert_eq!(vcx.update(|_, cx| client(cx, |c| c.tabs.len())), tabs + 1);
    let (on, msg) = shown(win, &mut vcx);
    assert!(on && msg.is_some());
}

fn enable_agent(vcx: &mut VisualTestContext, rx: &mut Rx, name: &str) {
    vcx.update(|_, cx| client(cx, Client::refresh_agents));
    let id = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|c| match c {
            Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
            _ => None,
        })
        .unwrap();
    let row = |n: &str| json!({"name": n, "canonical_session": null, "worker_session": null, "last_session": null});
    let body = json!({"profiles": [row("default"), row(name)]});
    vcx.update(|_, cx| {
        client(cx, |c| {
            c.event(Event::Result {
                id,
                result: Ok(body),
            })
        })
    });
}

fn fork_slot(rx: &mut Rx) -> Option<(u64, Rx)> {
    std::iter::from_fn(|| rx.try_recv().ok()).find_map(|c| match c {
        Command::Fork { slot, commands } => Some((slot, commands)),
        _ => None,
    })
}

fn fire_wake(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, payload: Value) {
    win.update(vcx, |ws, _, cx| {
        client(cx, |c| {
            c.wake_word_event(
                "event",
                &json!({"type": "wake.detected", "payload": payload}),
            );
        });
        on_sync(ws, cx);
    })
    .unwrap();
    vcx.run_until_parked();
}

#[gpui::test]
fn b1_unavailable_profile_resumes_without_recording_into_previous_chat(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    listen(win, &mut vcx, &mut rx);
    win.update(&mut vcx, |ws, _, _| {
        let conn = direct_conn("http://127.0.0.1:9".into(), "tok-secret-42".into());
        ws.secondary.upstream().set_connection(Some(conn));
    })
    .unwrap();
    let tabs = vcx.update(|_, cx| client(cx, |c| c.tabs.len()));
    fire_wake(
        win,
        &mut vcx,
        json!({"phrase": "hey ghost", "profile": "missing", "start_new_session": true}),
    );
    // Refused switch must not open a tab, must not invoke voice (no denied toast), and must resume.
    answer(&mut vcx, &mut rx, "wake.resume", json!({"resumed": true}));
    assert_eq!(vcx.update(|_, cx| client(cx, |c| c.tabs.len())), tabs);
    let (on, msg) = shown(win, &mut vcx);
    assert!(on && msg.is_none());
    win.read_with(&vcx, |ws, _| {
        assert_eq!(norm_profile(&ws.workspace.active_profile), "default");
        assert!(!ws.voice.is_busy());
    })
    .unwrap();
}

#[gpui::test]
fn b1_cold_switch_waits_for_online_and_resumes_if_switched_away_or_expired(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx) = open(cx);
    listen(win, &mut vcx, &mut rx);
    enable_agent(&mut vcx, &mut rx, "ops");
    win.update(&mut vcx, |ws, _, _| {
        let conn = direct_conn("http://127.0.0.1:9".into(), "tok-secret-42".into());
        ws.secondary.upstream().set_connection(Some(conn));
    })
    .unwrap();
    fire_wake(
        win,
        &mut vcx,
        json!({"phrase": "hey ops", "profile": "ops", "start_new_session": true}),
    );
    let (ops_slot, _ops_rx) = fork_slot(&mut rx).unwrap();
    // Still connecting: no toast (toggle_voice not yet called), no premature wake.resume.
    assert!(wake_call(&mut rx).is_none());
    assert_eq!(shown(win, &mut vcx), (true, None));
    assert!(vcx.update(|_, cx| control(cx, |c| c.pending_capture.is_some())));
    // Sync while still connecting keeps pending capture and preserves the parked home listener.
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.connection_mode, ConnectionMode::Connecting);
        on_sync(ws, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(wake_call(&mut rx).is_none());
    assert!(vcx.update(|_, cx| control(cx, |c| c.listening && c.pending_capture.is_some())));

    // Switching back away cancels pending capture and resumes without recording in default.
    win.update(&mut vcx, |ws, window, cx| {
        client(cx, |c| c.select(0));
        ws.sync_live_after(window, cx);
        on_sync(ws, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    answer(&mut vcx, &mut rx, "wake.resume", json!({"resumed": true}));
    assert!(vcx.update(|_, cx| control(cx, |c| c.pending_capture.is_none())));
    assert_eq!(shown(win, &mut vcx), (true, None));

    // Another cold detection that completes connecting triggers voice capture on beta.
    enable_agent(&mut vcx, &mut rx, "beta");
    fire_wake(
        win,
        &mut vcx,
        json!({"phrase": "hey beta", "profile": "beta", "start_new_session": true}),
    );
    let (beta_slot, _beta_rx) = fork_slot(&mut rx).unwrap();
    assert_ne!(beta_slot, ops_slot);
    assert!(wake_call(&mut rx).is_none());
    win.update(&mut vcx, |ws, window, cx| {
        client(cx, |c| {
            c.event(Event::Agent {
                slot: beta_slot,
                event: Box::new(Event::Connecting(String::new())),
            });
            c.event(Event::Agent {
                slot: beta_slot,
                event: Box::new(Event::Connected),
            });
        });
        ws.sync_live_after(window, cx);
        on_sync(ws, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    // Voice attempted on beta (denied by test guard -> toast), then resumed.
    answer(&mut vcx, &mut rx, "wake.resume", json!({"resumed": true}));
    let (on, msg) = shown(win, &mut vcx);
    assert!(on && msg.is_some());
    win.read_with(&vcx, |ws, _| {
        assert_eq!(norm_profile(&ws.workspace.active_profile), "beta");
    })
    .unwrap();
}

#[gpui::test]
fn b1_cold_switch_pending_capture_expires_after_timeout(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    listen(win, &mut vcx, &mut rx);
    enable_agent(&mut vcx, &mut rx, "slow");
    fire_wake(
        win,
        &mut vcx,
        json!({"phrase": "hey slow", "profile": "slow", "start_new_session": false}),
    );
    let _ = fork_slot(&mut rx);
    assert!(wake_call(&mut rx).is_none());
    vcx.executor()
        .advance_clock(PENDING_CAPTURE_TIMEOUT + Duration::from_secs(1));
    vcx.run_until_parked();
    answer(&mut vcx, &mut rx, "wake.resume", json!({"resumed": true}));
    assert!(vcx.update(|_, cx| control(cx, |c| c.pending_capture.is_none())));
    assert_eq!(shown(win, &mut vcx), (true, None));
}

#[gpui::test]
fn b2_disconnect_clears_phantom_listener_while_parked_home_survives_switch(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx) = open(cx);
    listen(win, &mut vcx, &mut rx);
    enable_agent(&mut vcx, &mut rx, "ops");
    // Ordinary switch to a parked/connecting agent leaves the online home listener armed.
    win.update(&mut vcx, |ws, window, cx| {
        ws.handle_sidebar_action(SidebarAction::NewChatForAgent("ops".into()), window, cx);
        on_sync(ws, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| control(cx, |c| c.listening)));
    assert!(wake_call(&mut rx).is_none());

    // Client::disconnect resets `wake.word.home` to None; sync clears phantom listening state.
    win.update(&mut vcx, |ws, _, cx| {
        client(cx, Client::disconnect);
        ws.connection_mode = ConnectionMode::Disconnected;
        on_sync(ws, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    while rx.try_recv().is_ok() {}
    assert_eq!(shown(win, &mut vcx), (false, None));
    assert!(vcx.update(|_, cx| control(cx, |c| !c.listening && c.probed.is_none())));

    // Reconnecting (even without bumping connection_generation) re-probes and rearms cleanly.
    win.update(&mut vcx, |ws, _, cx| {
        client(cx, |c| {
            c.connect(direct_conn(
                "http://127.0.0.1:9".into(),
                "tok-secret-42".into(),
            ));
            c.phase = Phase::Online;
        });
        ws.connection_mode = ConnectionMode::Connected;
        on_sync(ws, cx);
        arm_if_enabled(ws, cx);
    })
    .unwrap();
    answer(&mut vcx, &mut rx, "wake.status", status(true, "local"));
    answer(&mut vcx, &mut rx, "wake.start", json!({"started": true}));
    assert_eq!(shown(win, &mut vcx), (true, None));
}

#[gpui::test]
fn the_switch_names_the_phrase_the_gateway_listens_for(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    let phrase = |vcx: &mut VisualTestContext| {
        win.read_with(vcx, |ws, _| ws.workspace.composer.wake_phrase.clone())
            .unwrap()
    };
    assert_eq!(phrase(&mut vcx), "");
    toggle(win, &mut vcx);
    let mut body = status(false, "local");
    body["phrase"] = json!("  good \n morning ");
    answer(&mut vcx, &mut rx, "wake.status", body);
    let started = json!({"started": true, "capture": "local", "enabled_persisted": true});
    answer(&mut vcx, &mut rx, "wake.start", started);
    assert_eq!(phrase(&mut vcx), "good morning");
    // A status that does not say keeps the last one.
    toggle(win, &mut vcx);
    let body = json!({"stopped": true, "disabled_persisted": true, "reason": null});
    answer(&mut vcx, &mut rx, "wake.stop", body);
    toggle(win, &mut vcx);
    answer(&mut vcx, &mut rx, "wake.status", status(false, "client"));
    assert_eq!(phrase(&mut vcx), "good morning");
}

#[gpui::test]
fn the_arrow_beside_the_microphone_opens_voice_options_and_explains_a_refusal(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx) = open(cx);
    vcx.simulate_resize(gpui::size(gpui::px(1400.0), gpui::px(900.0)));
    vcx.run_until_parked();
    let click = |vcx: &mut VisualTestContext, selector: &'static str| {
        let _ = vcx.refresh();
        vcx.run_until_parked();
        let at = vcx.debug_bounds(selector).expect(selector).center();
        vcx.simulate_click(at, gpui::Modifiers::default());
        vcx.run_until_parked();
    };
    click(&mut vcx, "portal-composer-voice-toggle");
    let _ = vcx.refresh();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("composer-voice-menu").is_some());
    assert!(vcx.debug_bounds("composer-more-menu").is_none());

    // The switch flips at once, and back with the reason beside it instead of in a toast.
    click(&mut vcx, "composer-voice-wake");
    assert_eq!(shown(win, &mut vcx), (true, None));
    answer(&mut vcx, &mut rx, "wake.status", status(true, "local"));
    let body = json!({"started": false, "reason": "owned"});
    answer(&mut vcx, &mut rx, "wake.start", body);
    assert_eq!(shown(win, &mut vcx), (false, None));
    let notice = |vcx: &mut VisualTestContext| {
        win.update(vcx, |ws, _, _| ws.workspace.composer.wake_notice.clone())
            .unwrap()
    };
    assert_eq!(notice(&mut vcx), "Another surface owns the listener");
    // Trying again clears it; the menu stays open for that.
    click(&mut vcx, "composer-voice-wake");
    assert_eq!(notice(&mut vcx), "");
}

#[gpui::test]
fn more_menu_syncs_pending_and_refusal_notice_across_windows_with_no_open_rpc(
    cx: &mut TestAppContext,
) {
    let (win1, mut vcx1, mut rx) = open(cx);
    let win2 = cx.add_window(|_, cx| {
        Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx2 = VisualTestContext::from_window(win2.into(), cx);
    vcx1.run_until_parked();
    vcx2.run_until_parked();
    while rx.try_recv().is_ok() {}

    // Opening More or Attach sends zero gateway RPCs.
    win2.update(&mut vcx2, |ws, _, cx| {
        ws.workspace.composer.open_menu = ComposerMenu::Attach;
        cx.notify();
    })
    .unwrap();
    vcx2.run_until_parked();
    assert!(rx.try_recv().is_err(), "opening Attach must not send RPCs");
    win2.update(&mut vcx2, |ws, _, cx| {
        ws.workspace.composer.open_menu = ComposerMenu::More;
        cx.notify();
    })
    .unwrap();
    vcx2.run_until_parked();
    assert!(rx.try_recv().is_err(), "opening More must not send RPCs");
    assert!(vcx2.debug_bounds("composer-more-wake-hint").is_none());

    // Starting wake word in window 1 marks pending on window 1 and syncs to window 2.
    win1.update(&mut vcx1, |ws, _, cx| {
        ws.toggle_wake_word(cx);
    })
    .unwrap();
    vcx1.run_until_parked();
    win2.update(&mut vcx2, |ws, _, cx| {
        on_sync(ws, cx);
        cx.notify();
    })
    .unwrap();
    vcx2.run_until_parked();
    assert!(
        win1.read_with(&vcx1, |ws, _| ws.workspace.composer.wake_word_pending)
            .unwrap()
    );
    assert!(
        win2.read_with(&vcx2, |ws, _| ws.workspace.composer.wake_word_pending)
            .unwrap()
    );

    // Refusal clears pending and syncs the problem notice to both windows (including win2's hint).
    answer(&mut vcx1, &mut rx, "wake.status", status(true, "local"));
    answer(
        &mut vcx1,
        &mut rx,
        "wake.start",
        json!({"started": false, "reason": "owned"}),
    );
    win2.update(&mut vcx2, |ws, _, cx| {
        on_sync(ws, cx);
        cx.notify();
    })
    .unwrap();
    vcx2.run_until_parked();
    let _ = vcx2.refresh();
    vcx2.run_until_parked();
    let (pending2, notice2) = win2
        .read_with(&vcx2, |ws, _| {
            (
                ws.workspace.composer.wake_word_pending,
                ws.workspace.composer.wake_notice.clone(),
            )
        })
        .unwrap();
    assert!(!pending2);
    assert_eq!(notice2, "Another surface owns the listener");
    assert!(vcx2.debug_bounds("composer-more-wake-hint").is_some());

    // After syncing, is_stale is false (no repeat deferred project loop).
    let stale = win2
        .update(&mut vcx2, |ws, _, cx| {
            let (on, pending) = control(cx, |c| (c.shown_on(), c.pending));
            crate::wake_phrase::is_stale(ws, on, pending, cx)
        })
        .unwrap();
    assert!(!stale);
}

#[gpui::test]
fn wake_pending_clears_on_background_timeout_lost_home_and_second_window(cx: &mut TestAppContext) {
    let (win1, mut vcx1, _rx) = open(cx);
    let win2 = cx.add_window(|_, cx| {
        Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx2 = VisualTestContext::from_window(win2.into(), cx);
    vcx1.run_until_parked();
    vcx2.run_until_parked();

    // 1. Non-gesture (background) start whose request never answers expires after TOGGLE_TIMEOUT.
    win1.update(&mut vcx1, |_, _, cx| start(false, cx)).unwrap();
    vcx1.run_until_parked();
    win2.update(&mut vcx2, |ws, _, cx| {
        on_sync(ws, cx);
        cx.notify();
    })
    .unwrap();
    vcx2.run_until_parked();
    assert!(vcx1.update(|_, cx| control(cx, |c| c.pending)));
    assert!(
        win2.read_with(&vcx2, |ws, _| ws.workspace.composer.wake_word_pending)
            .unwrap()
    );
    vcx1.background_executor
        .advance_clock(TOGGLE_TIMEOUT + Duration::from_secs(1));
    vcx1.run_until_parked();
    vcx2.run_until_parked();
    assert!(
        !vcx1.update(|_, cx| control(cx, |c| c.pending)),
        "background wake start must clear pending on timeout"
    );
    // Window 2 clears wake_word_pending without waiting for on_sync.
    assert!(
        !win2
            .read_with(&vcx2, |ws, _| ws.workspace.composer.wake_word_pending)
            .unwrap(),
        "second window must clear wake_word_pending immediately on start timeout"
    );

    // 2. Going offline while pending (even before home slot is set) clears pending immediately.
    vcx1.update(|_, cx| {
        control(cx, |c| {
            let _ = c.begin();
        });
    });
    win1.update(&mut vcx1, |ws, _, cx| {
        ws.connection_mode = ConnectionMode::Disconnected;
        on_sync(ws, cx);
    })
    .unwrap();
    vcx1.run_until_parked();
    assert!(
        !vcx1.update(|_, cx| control(cx, |c| c.pending)),
        "going offline while pending must clear pending"
    );
}
