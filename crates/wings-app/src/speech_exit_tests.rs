use super::*;
use wings_shell::model::NavDestination as Page;
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_transcript::turn_facts::ReadAloud;

fn reading(cx: &mut TestAppContext, auto: bool) -> (WindowHandle<Ws>, VisualTestContext, Shared) {
    let (win, mut vcx) = open(cx);
    let log = Shared::default();
    if auto {
        enable_with(win, &mut vcx, &log);
        turn(win, &mut vcx, "One.");
    } else {
        win.update(&mut vcx, |ws, _, cx| {
            cx.update_default_global::<SpeakController, _>(|c, _| c.io = fake_io(&log));
            ws.workspace.transcript.messages = vec![TranscriptMessage {
                id: "a".into(),
                role: MessageRole::Assistant,
                content: "One.".into(),
                ..Default::default()
            }]
            .into();
            manual::toggle(ws, "a", false, cx);
        })
        .unwrap();
    }
    vcx.run_until_parked();
    assert_eq!(spoken(&log), ["One."]);
    (win, vcx, log)
}

fn started(log: &Shared, vcx: &mut VisualTestContext) -> Arc<AtomicBool> {
    let (start, cancel) = {
        let g = log.lock().unwrap();
        let job = &g.spoken[0];
        (job.job.started.clone().unwrap(), Arc::clone(&job.cancel))
    };
    start.try_send(()).unwrap();
    vcx.run_until_parked();
    assert!(!cancel.load(Ordering::Acquire));
    cancel
}

fn visit(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, page: Page) {
    win.update(vcx, |ws, w, cx| {
        ws.navigate_to(page, std::time::Instant::now(), w, cx);
        assert_eq!(ws.shell.active_nav, page);
        on_sync(ws, cx);
    })
    .unwrap();
    vcx.run_until_parked();
}

#[gpui::test]
fn a_manual_read_continues_across_pages_and_can_still_be_stopped(cx: &mut TestAppContext) {
    let (win, mut vcx, log) = reading(cx, false);
    let cancel = started(&log, &mut vcx);
    for page in [Page::Settings, Page::Library, Page::Inbox, Page::Chats] {
        visit(win, &mut vcx, page);
        assert!(!cancel.load(Ordering::Acquire));
    }
    win.update(&mut vcx, |ws, _, cx| {
        // Turning off automatic speech does not stop a manually started clip.
        toggle_speak_replies(ws, cx);
        toggle_speak_replies(ws, cx);
        assert!(!cancel.load(Ordering::Acquire));
        assert_eq!(
            manual::state(ws, cx.entity_id(), cx).1,
            Some(("a".into(), ReadAloud::Speaking))
        );
        manual::toggle(ws, "a", false, cx);
    })
    .unwrap();
    assert!(cancel.load(Ordering::Acquire));
    assert_eq!(spoken(&log), ["One."]);
}

#[gpui::test]
fn leaving_chat_unsubscribes_without_cutting_an_auto_reply(cx: &mut TestAppContext) {
    let (win, mut vcx, log) = reading(cx, true);
    turn(win, &mut vcx, "Held.");
    let cancel = Arc::clone(&log.lock().unwrap().spoken[0].cancel);
    visit(win, &mut vcx, Page::Settings);
    assert!(!cancel.load(Ordering::Acquire));
    end(&log, &mut vcx, Ok(()));
    turn(win, &mut vcx, "While away.");
    visit(win, &mut vcx, Page::Chats);
    assert_eq!(spoken(&log), ["One."]);
    turn(win, &mut vcx, "Back.");
    assert_eq!(spoken(&log), ["One.", "Back."]);
}

#[gpui::test]
fn closing_the_owning_window_stops_playback(cx: &mut TestAppContext) {
    for auto in [false, true] {
        let (win, mut vcx, log) = reading(cx, auto);
        let cancel = started(&log, &mut vcx);
        let other = attach_window(cx, "http://127.0.0.1:9");
        other.update(&mut vcx, |_, w, _| w.remove_window()).unwrap();
        vcx.run_until_parked();
        assert!(!cancel.load(Ordering::Acquire));
        win.update(&mut vcx, |_, w, _| w.remove_window()).unwrap();
        vcx.run_until_parked();
        assert!(cancel.load(Ordering::Acquire));
        assert!(cx.read(|cx| cx.global::<SpeakController>().active.is_none()));
    }
}

#[gpui::test]
fn connection_loss_cuts_only_audio_still_waiting_for_the_server(cx: &mut TestAppContext) {
    for auto in [false, true] {
        for playing in [false, true] {
            let (win, mut vcx, log) = reading(cx, auto);
            let cancel = if playing {
                started(&log, &mut vcx)
            } else {
                Arc::clone(&log.lock().unwrap().spoken[0].cancel)
            };
            win.update(&mut vcx, |ws, _, cx| {
                ws.connection_mode = ConnectionMode::Disconnected;
                cx.global_mut::<Pcg>().0.phase = Phase::Lost;
                on_sync(ws, cx);
            })
            .unwrap();
            vcx.run_until_parked();
            assert_eq!(
                cancel.load(Ordering::Acquire),
                !playing,
                "auto={auto}, playing={playing}"
            );
            end(&log, &mut vcx, Ok(()));
            win.update(&mut vcx, |_, w, _| w.remove_window()).unwrap();
            vcx.run_until_parked();
            cx.update(|cx| cx.global_mut::<SpeakController>().enabled = Some(false));
        }
    }
}

struct ExitFlag(Arc<AtomicBool>);
impl Drop for ExitFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[test]
fn slow_lease_thread_exits_before_test_context_drops() {
    let exited = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let (exited_w, done_w) = (Arc::clone(&exited), Arc::clone(&done));
    let dispatcher = gpui::TestDispatcher::new(0);
    let scheduler = dispatcher.scheduler().clone();
    {
        let mut cx = TestAppContext::build(dispatcher, None);
        let (win, mut vcx) = open(&mut cx);
        let log = Shared::default();
        let mut io = fake_io(&log);
        let inner = io.lease;
        let flag = ExitFlag(exited_w);
        io.lease = Arc::new(move |conn, profile, active| {
            let _keep = &flag;
            std::thread::sleep(Duration::from_millis(40));
            inner(conn, profile, active);
            if !active {
                done_w.store(true, Ordering::Release);
            }
        });
        win.update(&mut vcx, |ws, _, cx| {
            cx.update_default_global::<SpeakController, _>(|c, _| c.io = io);
            toggle_speak_replies(ws, cx);
        })
        .unwrap();
        turn(win, &mut vcx, "One.");
        let _ = started(&log, &mut vcx);
        win.update(&mut vcx, |_, w, _| w.remove_window()).unwrap();
        vcx.run_until_parked();
        // Drop `log` without ending the active speech or waiting for `wings-tts-lease`,
        // matching `closing_the_owning_window_stops_playback`.
        drop(log);
    }
    scheduler.end_test();
    assert!(
        done.load(Ordering::Acquire) && exited.load(Ordering::Acquire),
        "wings-tts-lease thread must exit before TestAppContext drops"
    );
}
