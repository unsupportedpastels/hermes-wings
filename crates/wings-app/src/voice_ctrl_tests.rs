use super::*;
use crate::{RuntimeOptions, fixture_loader::LoadedWorkspace};
use crate::{globals::ProtocolClientGlobal as Pcg, live_client::direct_conn};
use gpui::{AppContext, Focusable};
use wings_composer::model::ComposerMenu;
use wings_shell::model::ShellAction;

fn arm_in_flight(ws: &mut Ws, voice_gen: u64) -> (VoiceTarget, Arc<AtomicBool>) {
    let target = VoiceTarget::capture(ws);
    ws.voice.generation = voice_gen.wrapping_sub(1);
    let (_, flag) = begin_in_flight(ws, target.clone(), false);
    ws.workspace.composer.transcribing = true;
    (target, flag)
}

#[test]
fn controller_default_cancel_sets_flag_and_append_transcript() {
    crate::install_test_guards();
    let (mut c, flag) = (VoiceController::default(), Arc::new(AtomicBool::new(false)));
    assert!(!c.is_recording() && !c.is_busy() && c.generation() == 0);
    (c.in_flight_gen, c.in_flight_cancel) = (Some(1), Some(Arc::clone(&flag)));
    c.target = Some(VoiceTarget::default());
    assert!(c.is_busy());
    c.cancel();
    assert!(flag.load(Ordering::Acquire) && !c.is_busy() && c.generation() == 1);
    assert!(!c.is_recording() && c.in_flight_cancel.is_none() && c.target.is_none());
    let drop_flag = Arc::new(AtomicBool::new(false));
    c.in_flight_cancel = Some(Arc::clone(&drop_flag));
    drop(c);
    assert!(drop_flag.load(Ordering::Acquire));
    let at = append_transcript;
    assert!(at("", "hello") == "hello" && at("hi", "   ") == "hi");
    assert!(at("   ", "  hello  ") == "hello" && at("", "").is_empty());
    assert!(at("hi", "there") == "hi there" && at("hi ", "there") == "hi there");
}

#[test]
fn transcribe_pcm_with_skips_upload_when_cancelled() {
    crate::install_test_guards();
    let pcm = Pcm {
        sample_rate: 16_000,
        samples: vec![120, -120, 60],
    };
    let run = |init, mid| {
        let (flag, mut chk, mut len) = (AtomicBool::new(init), false, 0);
        let ready = || {
            chk = true;
            flag.store(init || mid, Ordering::Release);
            Ok(true)
        };
        let up = |w: &[u8]| {
            len = w.len();
            Ok("hello".into())
        };
        (transcribe_pcm_with(&pcm, &flag, ready, up), chk, len)
    };
    assert!(matches!(run(true, false), (Ok(s), false, 0) if s.is_empty()));
    assert!(matches!(run(false, true), (Ok(s), true, 0) if s.is_empty()));
    assert!(matches!(run(false, false), (Ok(s), true, n) if s == "hello" && n > 0));

    // Cancelling while upload is in flight discards both late transcripts and late errors.
    for result in [Ok("late".into()), Err("late err".into())] {
        let flag = AtomicBool::new(false);
        let out = transcribe_pcm_with(
            &pcm,
            &flag,
            || Ok(true),
            |_| {
                flag.store(true, Ordering::Release);
                result
            },
        );
        assert!(matches!(out, Ok(s) if s.is_empty()));
    }
}

fn cancelled(ws: &Ws, f: &AtomicBool) -> bool {
    !ws.voice.is_busy() && f.load(Ordering::Acquire)
}
fn new_ws(cx: &mut gpui::TestAppContext, mode: ConnectionMode) -> gpui::Entity<Ws> {
    crate::install_test_guards();
    let (base, opts) = (LoadedWorkspace::empty(None), RuntimeOptions::default());
    cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
    cx.new(|cx| Ws::from_loaded(base, mode, opts, cx))
}
fn new_win(cx: &mut gpui::TestAppContext) -> gpui::WindowHandle<Ws> {
    crate::install_test_guards();
    let (base, opts) = (LoadedWorkspace::empty(None), RuntimeOptions::default());
    cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
    cx.add_window(|_, cx| Ws::from_loaded(base, ConnectionMode::Connected, opts, cx))
}

#[gpui::test]
fn toggle_and_finish_guard_voice_state(cx: &mut gpui::TestAppContext) {
    let v = new_ws(cx, ConnectionMode::Fixture);
    v.update(cx, |ws, cx| {
        toggle_voice(ws, cx);
        assert!(!ws.workspace.composer.voice_active);
        assert_eq!(
            ws.shell.toasts.last().unwrap().message.as_deref(),
            Some(FIXTURE_MSG)
        );
        ws.connection_mode = ConnectionMode::Connected;
        let (tc, fc) = arm_in_flight(ws, 1);
        let n = ws.shell.toasts.len();
        toggle_voice(ws, cx);
        assert!(
            cancelled(ws, &fc)
                && !ws.workspace.composer.transcribing
                && ws.voice.generation() == 2
                && ws.shell.toasts.len() == n
        );
        finish_transcription(ws, 1, &tc, "", Some(Ok("late".into())), cx);
        assert!(ws.workspace.composer.text.is_empty() && ws.shell.toasts.len() == n);
        let (u, tk) = ("http://127.0.0.1:9".into(), "tok-secret-42".into());
        let mut c = Connection::default();
        (c.url, c.token) = (u, tk);
        ws.secondary.upstream().set_connection(Some(c));
        toggle_voice(ws, cx);
        assert!(!ws.workspace.composer.voice_active && ws.shell.toasts.len() == n + 1);
        ws.workspace.create_new_chat(Some(&mut ws.shell));
        ws.workspace.active_session_id = Some("sess-a".into());
        (ws.workspace.active_profile, ws.live.connection_generation) = ("default".into(), 2);
        ws.workspace.composer.text = "Draft".into();
        ws.sync_composer_input(cx);
        let (target, _) = arm_in_flight(ws, 3);
        let mut wrong_conn = target.clone();
        wrong_conn.started_conn_gen = 1;
        finish_transcription(ws, 3, &wrong_conn, "", Some(Ok("stale".into())), cx);
        assert!(!ws.workspace.composer.transcribing && ws.workspace.composer.text == "Draft");
        let (target, _) = arm_in_flight(ws, 3);
        finish_transcription(ws, 2, &target, "", Some(Ok("stale".into())), cx);
        assert!(ws.workspace.composer.transcribing && ws.workspace.composer.text == "Draft");
        for mutate in [
            |t: &mut VoiceTarget| t.target_session_id = Some("sess-other".into()),
            |t: &mut VoiceTarget| t.target_tab_id = Some("tab-other".into()),
            |t: &mut VoiceTarget| t.target_profile = "research".into(),
        ] {
            let (mut bad, _) = arm_in_flight(ws, 4);
            mutate(&mut bad);
            finish_transcription(ws, 4, &bad, "", Some(Ok("wrong-chat".into())), cx);
            let c = &ws.workspace.composer;
            assert!(!c.transcribing && !ws.voice.is_busy() && c.text == "Draft");
        }
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        cx.set_global(Pcg(wings_protocol::core::Client::new(tx)));
        let (t, _) = arm_in_flight(ws, 5);
        finish_transcription(ws, 5, &t, "", Some(Ok("  hello ".into())), cx);
        assert_eq!(ws.workspace.composer.text, "Draft hello");
        assert_eq!(ws.composer_input.read(cx).text(), "Draft hello");
        let tab = &cx.global::<Pcg>().0.tabs[0];
        let want = Some((2, tab.view_id, "Draft hello".into()));
        assert!(tab.draft == "Draft hello" && ws.live_draft == want);
        let (t, _) = arm_in_flight(ws, 6);
        finish_transcription(ws, 6, &t, "", Some(Ok("  ".into())), cx);
        assert_eq!(ws.shell.toasts.last().unwrap().title, "No speech detected");
        let (t, _) = arm_in_flight(ws, 7);
        let err = Some(Err("err tok-secret-42".into()));
        finish_transcription(ws, 7, &t, "tok-secret-42", err, cx);
        let m = ws.shell.toasts.last().unwrap().message.as_deref().unwrap();
        assert!(!m.contains("tok-secret-42"));
    });
}

#[gpui::test]
fn toggle_voice_during_transcribing_cancels_and_suppresses_late_results(
    cx: &mut gpui::TestAppContext,
) {
    let win = new_win(cx);
    let (hit, ent) = (Arc::new(AtomicBool::new(false)), win.entity(cx).unwrap());
    let f = Arc::clone(&hit);
    let _sub = cx.update(|cx| cx.observe(&ent, move |_, _| f.store(true, Ordering::SeqCst)));
    let mut vcx = gpui::VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.create_new_chat(Some(&mut ws.shell));
        ws.workspace.active_session_id = Some("sess-a".into());
        ws.workspace.composer.text = "Draft".into();
        ws.sync_composer_input(cx);
        let (target, flag) = arm_in_flight(ws, 10);
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        let toasts = ws.shell.toasts.len();
        hit.store(false, Ordering::SeqCst);

        toggle_voice(ws, cx);
        assert!(cancelled(ws, &flag));
        assert_eq!(ws.voice.generation(), 11);
        assert!(!ws.workspace.composer.transcribing && !ws.workspace.composer.voice_active);
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
        assert_eq!(ws.shell.toasts.len(), toasts);

        for late in [
            Some(Ok("stale words".into())),
            Some(Ok("   ".into())),
            Some(Err("late timeout".into())),
            None,
        ] {
            finish_transcription(ws, 10, &target, "", late, cx);
            assert_eq!(ws.workspace.composer.text, "Draft");
            assert_eq!(ws.composer_input.read(cx).text(), "Draft");
            assert!(!ws.workspace.composer.transcribing && !ws.voice.is_busy());
            assert_eq!(ws.shell.toasts.len(), toasts);
        }

        // A stale completion arriving after a newer transcription starts does not cancel it.
        let (next_target, _) = arm_in_flight(ws, 12);
        finish_transcription(ws, 10, &target, "", Some(Ok("old".into())), cx);
        assert!(ws.workspace.composer.transcribing && ws.voice.in_flight_gen == Some(12));
        finish_transcription(ws, 12, &next_target, "", Some(Ok("fresh".into())), cx);
        assert!(!ws.workspace.composer.transcribing && ws.workspace.composer.text == "Draft fresh");

        // Even if only the UI transcribing flag is stuck true, toggle_voice clears it and bumps gen.
        let g = ws.voice.generation();
        ws.workspace.composer.transcribing = true;
        toggle_voice(ws, cx);
        assert!(!ws.workspace.composer.transcribing && ws.voice.generation() == g.wrapping_add(1));
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(hit.load(Ordering::SeqCst));
}

#[gpui::test]
fn disconnect_and_tab_or_session_changes_cancel_voice(cx: &mut gpui::TestAppContext) {
    let win = new_win(cx);
    win.update(cx, |ws, w, cx| {
        let t1 = ws.workspace.create_new_chat(Some(&mut ws.shell));
        let t2 = ws.workspace.create_new_chat(Some(&mut ws.shell));
        let (_, f) = arm_in_flight(ws, 1);
        ws.handle_shell_action(ShellAction::CloseTab(t1), w, cx);
        assert!(ws.voice.is_busy() && !f.load(Ordering::Acquire));
        ws.handle_shell_action(ShellAction::CloseTab(t2), w, cx);
        assert!(cancelled(ws, &f));
        ws.workspace.active_session_id = Some("sess-live".into());
        let (_, f) = arm_in_flight(ws, 2);
        ws.apply_live_session_delete("default", "sess-other", cx);
        assert!(ws.voice.is_busy() && !f.load(Ordering::Acquire));
        ws.apply_live_session_delete("default", "sess-live", cx);
        assert!(cancelled(ws, &f));
        let (_, f) = arm_in_flight(ws, 3);
        ws.workspace.active_session_id = Some("s2".into());
        cancel_if_disconnected(ws);
        assert!(cancelled(ws, &f));
        let (_, f) = arm_in_flight(ws, 4);
        ws.live.connection_generation += 1;
        cancel_if_disconnected(ws);
        assert!(cancelled(ws, &f));
        let (_, f) = arm_in_flight(ws, 5);
        ws.disconnect(cx);
        assert!(cancelled(ws, &f) && !ws.workspace.composer.transcribing);
        ws.connection_mode = ConnectionMode::Connected;
        let (_, f) = arm_in_flight(ws, 6);
        ws.cancel_connect(cx);
        assert!(cancelled(ws, &f));
        ws.connection_mode = ConnectionMode::Connected;
        let (_, f) = arm_in_flight(ws, 7);
        let c = direct_conn("https://gw.example.test:8443/api".into(), String::new());
        ws.connect_connection(c, w, cx);
        assert!(cancelled(ws, &f));
    })
    .unwrap();
}

#[gpui::test]
fn offline_and_audio_in_errors_show_clear_toasts_and_clear_flags(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    assert_eq!(Mic::open().unwrap_err(), AudioInError::Denied);
    let v = new_ws(cx, ConnectionMode::Disconnected);
    v.update(cx, |ws, cx| {
        for mode in [ConnectionMode::Disconnected, ConnectionMode::Connecting] {
            (ws.connection_mode, ws.workspace.composer.voice_active) = (mode, true);
            let c = &mut ws.workspace.composer;
            (c.open_menu, c.model_cursor) = (ComposerMenu::Model, Some(1));
            (c.model_filter_open, c.model_filter_selected) = (true, true);
            let (_, flag) = arm_in_flight(ws, 1);
            toggle_voice(ws, cx);
            let (c, t) = (&ws.workspace.composer, ws.shell.toasts.last().unwrap());
            assert!(flag.load(Ordering::Acquire) && !c.voice_active && !c.transcribing);
            assert!(c.open_menu == ComposerMenu::None && c.model_cursor.is_none());
            assert!(!c.model_filter_open && !c.model_filter_selected);
            assert!(!ws.voice.is_busy() && t.title == TITLE && t.tone == ToastTone::Warning);
            assert_eq!(t.message.as_deref(), Some(OFFLINE_MSG));
        }
        ws.connection_mode = ConnectionMode::Connected;
        for (err, want) in [
            (AudioInError::Denied, DENIED_MSG),
            (AudioInError::Unavailable, UNAVAILABLE_MSG),
            (AudioInError::Unsupported, UNSUPPORTED_MSG),
        ] {
            ws.workspace.composer.voice_active = true;
            ws.voice.target = Some(VoiceTarget::capture(ws));
            apply_start_result(ws, Err(err), cx);
            let (c, t) = (&ws.workspace.composer, ws.shell.toasts.last().unwrap());
            assert!(!c.voice_active && !c.transcribing && ws.voice.target.is_none());
            assert!(t.title == TITLE && t.tone == ToastTone::Warning);
            assert_eq!(t.message.as_deref(), Some(want));
        }
        apply_start_result(ws, Err(AudioInError::Backend(-54)), cx);
        let b = ws.shell.toasts.last().unwrap();
        assert!(b.tone == ToastTone::Warning && b.message.as_deref().unwrap().contains("-54"));
    });
}

#[gpui::test]
fn async_start_and_settings_routes_and_model_focus(cx: &mut gpui::TestAppContext) {
    use wings_composer::model::ComposerAction as CA;
    let win = new_win(cx);
    let (hit, ent) = (Arc::new(AtomicBool::new(false)), win.entity(cx).unwrap());
    let f = Arc::clone(&hit);
    let _sub = cx.update(|cx| cx.observe(&ent, move |_, _| f.store(true, Ordering::SeqCst)));
    let mut vcx = gpui::VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.voice_active = true;
        cancel_voice(ws);
        assert!(!ws.workspace.composer.voice_active && !ws.workspace.composer.transcribing);
        hit.store(false, Ordering::SeqCst);
        start_capture_with(ws, async { Err(AudioInError::Unavailable) }, cx);
        assert!(ws.workspace.composer.voice_active && ws.voice.starting && ws.voice.is_busy());
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(hit.load(Ordering::SeqCst));
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.workspace.composer.voice_active && !ws.voice.is_busy());
        let last = ws.shell.toasts.last().and_then(|t| t.message.as_deref());
        assert_eq!(last, Some(UNAVAILABLE_MSG));
        let n = ws.shell.toasts.len();
        start_capture_with(ws, std::future::pending(), cx);
        let g1 = ws.voice.generation();
        toggle_voice(ws, cx);
        assert!(!ws.workspace.composer.voice_active && !ws.voice.is_busy());
        assert_eq!(ws.shell.toasts.len(), n);
        let t = VoiceTarget::capture(ws);
        let (vg, _) = begin_in_flight(ws, t.clone(), true);
        ws.workspace.composer.voice_active = true;
        finish_start(ws, g1, &t, Some(Err(AudioInError::Unavailable)), cx);
        assert!(ws.workspace.composer.voice_active && ws.voice.in_flight_gen == Some(vg));
        assert_eq!(ws.shell.toasts.len(), n);
        finish_start(ws, vg.wrapping_sub(1), &t, None, cx);
        assert!(ws.workspace.composer.voice_active);
        finish_start(ws, vg, &t, None, cx);
        assert!(!ws.workspace.composer.voice_active && ws.shell.toasts.len() == n + 1);
        let picker = cx.focus_handle();
        ws.pending_focus_root = true;
        w.focus(&picker, cx);
        ws.handle_composer_action_in(CA::ToggleMenu(ComposerMenu::Model), w, cx);
        assert!(picker.is_focused(w) && !ws.pending_focus_root);
        ws.handle_composer_action_in(CA::ToggleMenu(ComposerMenu::Model), w, cx);
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
        ws.handle_composer_action_in(CA::Focus, w, cx);
        ws.handle_composer_action_in(CA::ToggleMenu(ComposerMenu::Model), w, cx);
        assert!(ws.focus.is_focused(w));
        for (act, want) in [
            (CA::OpenModelSettings, "/settings?tab=config:model"),
            (CA::OpenVoiceSettings, "/settings?tab=config:voice"),
        ] {
            ws.handle_composer_action_in(act, w, cx);
            assert_eq!(ws.secondary.status(cx).route.as_deref(), Some(want));
        }
    })
    .unwrap();
    vcx.run_until_parked();
}

#[test]
fn cancel_aborts_stalled_http_transcription_without_poisoning_next() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    crate::install_test_guards();
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let conn = Connection {
        url: format!("http://{}", ln.local_addr().unwrap()),
        token: "tok-test".into(),
        ..Default::default()
    };
    let (ready_acc_tx, ready_acc_rx) = mpsc::channel();
    let (post_acc_tx, post_acc_rx) = mpsc::channel();
    let (rel_tx, rel_rx) = mpsc::channel::<()>();
    let reply_json = |ln: &TcpListener, body: &str| -> String {
        let mut s = crate::tests::accept_request(ln);
        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        let head = {
            let mut r = BufReader::new(&mut s);
            let (mut req, mut ln_buf, mut cl) = (String::new(), String::new(), 0usize);
            while r.read_line(&mut ln_buf).unwrap_or(0) > 2 {
                if req.is_empty() {
                    req = ln_buf.clone();
                }
                if ln_buf.to_ascii_lowercase().starts_with("content-length:") {
                    cl = ln_buf[15..].trim().parse().unwrap_or(0);
                }
                ln_buf.clear();
            }
            let mut payload = vec![0u8; cl];
            let _ = r.read_exact(&mut payload);
            req
        };
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = s.write_all(resp.as_bytes());
        head
    };
    let srv = std::thread::spawn(move || {
        let mut held = Vec::new();
        // 1. Stall GET /api/config without responding.
        let s1 = crate::tests::accept_request(&ln);
        let _ = s1.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = s1.peek(&mut [0u8; 1]);
        let _ = ready_acc_tx.send(());
        held.push(s1);
        // 2. Allow readiness, then stall POST /api/audio/transcribe without responding.
        let h_ready = reply_json(&ln, r#"{"stt":{"enabled":true}}"#);
        let s2 = crate::tests::accept_request(&ln);
        let _ = s2.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = s2.peek(&mut [0u8; 1]);
        let _ = post_acc_tx.send(());
        held.push(s2);
        // 3. Subsequent transcription succeeds cleanly on the same connection.
        let h_ready2 = reply_json(&ln, r#"{"stt":{"enabled":true}}"#);
        let h_post2 = reply_json(&ln, r#"{"ok":true,"transcript":"after cancel"}"#);
        let _ = rel_rx.recv_timeout(Duration::from_secs(2));
        drop(held);
        (h_ready, h_ready2, h_post2)
    });

    let run_and_cancel = |acc_rx: mpsc::Receiver<()>, label: &str| {
        let pcm = Pcm {
            sample_rate: 16_000,
            samples: vec![120, -120, 60],
        };
        let flag = Arc::new(AtomicBool::new(false));
        let w_flag = Arc::clone(&flag);
        let w_conn = conn.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let out = transcribe_pcm(&pcm, &w_conn, None, &w_flag);
            let _ = done_tx.send(out);
        });
        acc_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        let canceled_at = Instant::now();
        flag.store(true, Ordering::Release);
        let out = match done_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(out) => out,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!(
                "{label}: worker abort timed out after {:?}",
                canceled_at.elapsed()
            ),
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!(
                "{label}: worker disconnected before reporting abort after {:?}",
                canceled_at.elapsed()
            ),
        };
        let elapsed = canceled_at.elapsed();
        worker.join().unwrap();
        assert_eq!(out, WorkerOutcome::Canceled, "{label}: unexpected {out:?}");
        assert!(
            elapsed <= Duration::from_millis(500),
            "{label}: slow abort; canceled in {elapsed:?} (limit 500ms)"
        );
    };

    run_and_cancel(ready_acc_rx, "stalled-ready");
    run_and_cancel(post_acc_rx, "stalled-transcribe");

    let pcm = Pcm {
        sample_rate: 16_000,
        samples: vec![120, -120, 60],
    };
    let next = transcribe_pcm(&pcm, &conn, None, &AtomicBool::new(false));
    let _ = rel_tx.send(());
    let (h_ready, h_ready2, h_post2) = srv.join().unwrap();
    assert!(h_ready.starts_with("GET /api/config "));
    assert!(h_ready2.starts_with("GET /api/config "));
    assert!(h_post2.starts_with("POST /api/audio/transcribe "));
    assert_eq!(next, WorkerOutcome::Done(Ok("after cancel".into())));
}

#[gpui::test]
fn canceled_worker_outcome_is_silent_and_preserves_newer_recording(cx: &mut gpui::TestAppContext) {
    let v = new_ws(cx, ConnectionMode::Connected);
    v.update(cx, |ws, cx| {
        ws.workspace.composer.text = "Draft".into();
        ws.sync_composer_input(cx);
        let (target, _) = arm_in_flight(ws, 20);
        let toasts = ws.shell.toasts.len();
        finish_worker_outcome(ws, 20, &target, "", Some(WorkerOutcome::Canceled), cx);
        assert!(!ws.workspace.composer.transcribing && !ws.voice.is_busy());
        assert_eq!(ws.shell.toasts.len(), toasts);
        assert_eq!(ws.workspace.composer.text, "Draft");

        let (newer, newer_flag) = arm_in_flight(ws, 21);
        finish_worker_outcome(ws, 20, &target, "", Some(WorkerOutcome::Canceled), cx);
        assert!(ws.workspace.composer.transcribing && ws.voice.in_flight_gen == Some(21));
        assert!(!newer_flag.load(Ordering::Acquire));
        assert_eq!(ws.shell.toasts.len(), toasts);
        finish_worker_outcome(
            ws,
            21,
            &newer,
            "",
            Some(WorkerOutcome::Done(Ok("fresh".into()))),
            cx,
        );
        assert_eq!(ws.workspace.composer.text, "Draft fresh");

        let start_target = VoiceTarget::capture(ws);
        let (start_gen, _) = begin_in_flight(ws, start_target, true);
        ws.workspace.composer.voice_active = true;
        finish_worker_outcome(ws, 20, &target, "", Some(WorkerOutcome::Canceled), cx);
        assert!(ws.workspace.composer.voice_active && ws.voice.starting);
        assert_eq!(ws.voice.in_flight_gen, Some(start_gen));
        assert_eq!(ws.shell.toasts.len(), toasts);
    });
}

#[gpui::test]
fn group_chat_blocks_composer_actions_and_drops_stale_dictation(cx: &mut gpui::TestAppContext) {
    use crate::workspace_mutations::group_chat_glue::handle_group_action;
    use gpui::{VisualTestContext, px, size};
    use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};

    crate::install_test_guards();
    cx.update(|cx| {
        crate::globals::register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
    });
    let win = cx.open_window(size(px(1200.0), px(800.0)), |_, cx| {
        let mut loaded = LoadedWorkspace::empty(None);
        loaded.active_session_id = Some("s1".into());
        loaded.composer.text = "Draft".into();
        loaded.is_online = true;
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let key = "canonical:local:default:r1".to_owned();

    // Capture 1:1 VoiceTarget, open model menu, arm in-flight transcription with Next::Send.
    let (target, start_target, toasts_before) = win
        .update(&mut vcx, |ws, w, cx| {
            w.activate_window();
            ws.sync_composer_input(cx);
            ws.workspace.composer.open_menu = ComposerMenu::Model;
            let (t, _) = arm_in_flight(ws, 42);
            ws.voice.next = Next::Send;
            let st = VoiceTarget::capture(ws);
            ws.group_chats.sidebar.rooms.push(GroupChatRow {
                key: key.clone(),
                room_id: "r1".into(),
                name: "Ops".into(),
                member_count: 2,
                is_canonical: true,
                ..Default::default()
            });
            handle_group_action(ws, GroupChatAction::OpenRoom(key.clone()), w, cx);
            assert!(
                !ws.workspace.composer.transcribing && !ws.voice.is_busy(),
                "opening a room cancels active 1:1 dictation"
            );
            assert_eq!(
                ws.workspace.composer.open_menu,
                ComposerMenu::None,
                "opening a room closes the 1:1 model picker"
            );
            assert!(
                !t.matches(ws),
                "1:1 VoiceTarget must not match while in a group room"
            );
            // Late spoken text arriving after switching (even re-armed without cancel_if_disconnected)
            // must be dropped silently without modifying draft, sending, or toasting.
            ws.voice.generation = 42;
            ws.voice.in_flight_gen = Some(42);
            ws.voice.target = Some(t.clone());
            ws.voice.next = Next::Send;
            ws.workspace.composer.transcribing = true;
            let toasts_before = ws.shell.toasts.len();
            finish_worker_outcome(
                ws,
                42,
                &t,
                "",
                Some(WorkerOutcome::Done(Ok("leaked words".into()))),
                cx,
            );
            assert_eq!(ws.workspace.composer.text, "Draft");
            assert_eq!(ws.shell.toasts.len(), toasts_before);
            assert!(!ws.workspace.composer.transcribing);
            assert_eq!(ws.voice.next, Next::Nothing);

            // Late mic-open start must also be dropped silently.
            ws.voice.generation = 43;
            ws.voice.in_flight_gen = Some(43);
            ws.workspace.composer.voice_active = true;
            finish_start(ws, 43, &st, None, cx);
            assert!(!ws.workspace.composer.voice_active);
            assert_eq!(ws.shell.toasts.len(), toasts_before);

            // Locked rooms (e.g. journal not restored) refuse direct voice_ctrl calls silently.
            ws.group_chats
                .active_room
                .as_mut()
                .unwrap()
                .journal_restored = false;
            assert!(!ready_to_record(ws, cx));
            toggle_voice(ws, cx);
            assert_eq!(ws.shell.toasts.len(), toasts_before);
            assert!(!ws.workspace.composer.voice_active);
            ws.group_chats
                .active_room
                .as_mut()
                .unwrap()
                .journal_restored = true;

            // All non-focus / non-dictate composer.* actions must do nothing to the hidden 1:1 chat.
            ws.workspace.composer.effort_levels = vec![
                wings_composer::model::EffortLevel::Low,
                wings_composer::model::EffortLevel::Medium,
                wings_composer::model::EffortLevel::High,
            ];
            let effort_before = ws.workspace.composer.active_effort();
            let options_before = ws.workspace.composer.options.clone();
            for id in [
                "composer.modelPicker",
                "composer.voice",
                "composer.reasoningUp",
                "composer.reasoningDown",
                "composer.other",
            ] {
                crate::keymap_run::run_menu(ws, id, w, cx);
            }
            assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
            assert!(!ws.workspace.composer.voice_active);
            assert_eq!(ws.workspace.composer.active_effort(), effort_before);
            assert_eq!(ws.workspace.composer.options, options_before);
            assert_eq!(ws.shell.toasts.len(), toasts_before);
            assert!(!ws.workspace.composer.focused);

            // composer.focus and Cmd/Ctrl+L focus the room when unlocked, never the 1:1 composer.
            let room = ws.group_chats.active_room.as_mut().expect("room");
            room.journal_restored = true;
            room.sending = false;
            w.focus(&ws.focus.clone(), cx);
            crate::keymap_run::run_menu(ws, "composer.focus", w, cx);
            let room_input = ws.group_chats.room_input().expect("room input");
            assert!(
                room_input.read(cx).focus_handle(cx).is_focused(w),
                "composer.focus should focus unlocked room composer"
            );
            assert!(!ws.composer_input.read(cx).focus_handle(cx).is_focused(w));

            // Late finish_and_send and on_frame after switching must cancel without sending.
            ws.voice.generation = 44;
            ws.voice.target = Some(t.clone());
            ws.workspace.composer.voice_active = true;
            ws.voice.starting = true;
            finish_and_send(ws, cx);
            assert_eq!(ws.voice.next, Next::Nothing);
            assert!(!ws.workspace.composer.voice_active);
            ws.voice.target = Some(t.clone());
            assert!(!record::on_frame(
                ws,
                44,
                Ok(wings_platform::voice_clean::Heard::raw(vec![0; 16])),
                cx,
            ));

            // Locked room: neither composer.focus nor Cmd/Ctrl+L reaches hidden 1:1 composer.
            ws.group_chats.active_room.as_mut().unwrap().sending = true;
            w.focus(&ws.focus.clone(), cx);
            crate::keymap_run::run_menu(ws, "composer.focus", w, cx);
            assert!(!ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
            assert!(!ws.workspace.composer.focused);
            (t, st, toasts_before)
        })
        .unwrap();
    let _ = (target, start_target);

    // Mounted keyboard dispatch while in a room: ctrl-shift-d and secondary-shift-m do not leak;
    // secondary-l respects lock state.
    let _ = vcx.refresh();
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| {
            crate::workspace_mutations::group_chat_glue::has_active_room(ws)
        })
        .unwrap(),
        "room must remain active after render"
    );
    let os = vcx.update(|_, cx| cx.platform_info().os);
    for spec in ["ctrl-shift-d", "secondary-shift-m", "secondary-l"] {
        vcx.dispatch_keystroke(
            win.into(),
            gpui::Keystroke::parse_with_os(spec, os).expect("key"),
        );
        vcx.run_until_parked();
    }
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
        assert!(!ws.workspace.composer.voice_active);
        assert_eq!(ws.shell.toasts.len(), toasts_before);
        assert!(!ws.workspace.composer.focused);
        assert!(ws.group_chats.active_room.is_some());
        let _ = cx;
    })
    .unwrap();
    win.update(&mut vcx, |ws, w, cx| {
        ws.group_chats.active_room.as_mut().unwrap().sending = false;
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.dispatch_keystroke(
        win.into(),
        gpui::Keystroke::parse_with_os("secondary-l", os).expect("secondary-l"),
    );
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        let ri = ws.group_chats.room_input().expect("room input");
        assert!(ri.read(cx).focus_handle(cx).is_focused(w));
        assert!(!ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
    })
    .unwrap();
}

#[gpui::test]
fn late_dictation_keeps_the_composition_and_waits_for_a_fresh_send(cx: &mut gpui::TestAppContext) {
    use gpui::EntityInputHandler;
    use wings_protocol::api::Command;
    use wings_protocol::core::{Client, Phase};
    let win = new_win(cx);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut v = gpui::VisualTestContext::from_window(win.into(), cx);
    win.update(&mut v, |ws, w, cx| {
        let mut c = Client::new(tx);
        c.phase = Phase::Online;
        c.chat.id = "session".into();
        cx.set_global(Pcg(c));
        ws.project_client_now(cx);
        w.activate_window();
        w.focus(&ws.composer_input.focus_handle(cx), cx);
    })
    .unwrap();
    v.run_until_parked();
    v.simulate_input("existing");
    let target = win
        .update(&mut v, |ws, _, cx| {
            let (t, _) = arm_in_flight(ws, 5);
            ws.voice.next = Next::Send;
            cx.notify();
            t
        })
        .unwrap();
    v.run_until_parked();
    win.update(&mut v, |ws, w, cx| {
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        ws.composer_input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "に", None, w, cx)
        });
    })
    .unwrap();
    v.run_until_parked();
    win.update(&mut v, |ws, _, cx| {
        assert_eq!(ws.composer_input.read(cx).text(), "existingに");
        finish_transcription(ws, 5, &target, "", Some(Ok("spoken words".into())), cx);
    })
    .unwrap();
    v.run_until_parked();
    let mut next = || {
        std::iter::from_fn(|| rx.try_recv().ok()).find_map(|c| match c {
            Command::Rpc { method, params, .. } if method == "prompt.submit" => {
                Some(params["text"].clone())
            }
            _ => None,
        })
    };
    assert_eq!(next(), None);
    win.update(&mut v, |ws, w, cx| {
        assert_eq!(cx.global::<Pcg>().0.draft, "existing spoken words");
        ws.composer_input.update(cx, |i, cx| {
            assert_eq!(i.text(), "existingに spoken words");
            assert!(i.marked_range().is_some());
            i.replace_text_in_range(None, "日本", w, cx);
        });
    })
    .unwrap();
    v.run_until_parked();
    assert_eq!(next(), None);
    v.simulate_keystrokes("enter");
    assert_eq!(next().unwrap(), "existing日本 spoken words");
    assert_eq!(next(), None);
}
